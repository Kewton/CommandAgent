use std::collections::BTreeSet;

use crate::planner::adjudication::contract::IntentId;
use crate::planner::profile::ProfileId;
use crate::planner::profile_descriptor::{DATA_PROFILE_ID, GENERIC_PROFILE_ID, NEXTJS_PROFILE_ID};

use super::ambiguity::{ClassifierProvenance, ProposalStatus, RouteProposal};
use super::band_catalog::BandValue;
use super::confirmation::ConfirmationIdentity;
use super::family_catalog::{TASK_FAMILY_CATALOG, TaskFamilyId};
use super::route::{DeterministicResolution, DeterministicRouteResult, RouteBasis, RouteCandidate};
use super::unmeasured_route::UNMEASURED_LABEL;

pub const TYPED_UNKNOWN_NO_DETERMINISTIC_CANDIDATE: &str =
    "typed_unknown:no_deterministic_candidate";
pub const GENERIC_FALLBACK_PARSE_REASON: &str = "generic_fallback:no_profile_or_family_evidence";
pub const GENERIC_UNMEASURED_CONTRACT_REF: &str = "generic/unmeasured";
pub const GENERIC_EXECUTION_HONESTY_CHECK: &str = "generic_execution_honesty";
pub const GENERIC_UNMEASURED_FALLBACK_RULE: &str = "generic.fallback";
pub const GENERIC_GATE_ONE_NOTICE: &str =
    "一般の generic の profile（未計測）で、profile 専用の自動の受入の契約がない";
pub const GENERIC_UNMEASURED_TERMINAL_NOTICE: &str =
    "実行完了（generic / 専用検証契約なし・保証水準: unverified/static）";
pub const GENERIC_PACK_UNAVAILABLE_MESSAGE: &str = "Pack change refused: generic の profile には検証パックのカタログがないため /pack は使えません。";
pub const GENERIC_DIRECTIVE_OUT_OF_SCOPE: &str =
    "Directive refused: generic の profile では追加指示の継続は対象外です。";
pub const GENERIC_DIRECTIVE_SHELL_MESSAGE: &str =
    "generic の profile では追加指示の継続は対象外です";
pub const GENERIC_CONFIRM_DIRECTIVE_OUT_OF_SCOPE: &str = "Directive confirmation refused: generic の profile では /confirm-directive の続きは対象外です。";
pub const GENERIC_SHELL_PACK_MESSAGE: &str =
    "generic の profile には検証パックのカタログがないため pack を変更できません";
pub const GENERIC_FULL_MEANING: &str =
    "profile 専用の受入契約がないため、コマンドが成功しても保証は unverified/static のまま";

static GENERIC_UNMEASURED_BAND: BandValue = BandValue {
    profile: GENERIC_PROFILE_ID,
    intent: IntentId::Create,
    family: TaskFamilyId::Unknown,
    full: 0,
    denominator: 0,
    display_rate: UNMEASURED_LABEL,
    arm: UNMEASURED_LABEL,
    measurement: UNMEASURED_LABEL,
    source: UNMEASURED_LABEL,
    full_meaning: GENERIC_FULL_MEANING,
};

fn is_profile_evidence_rule(rule: &str) -> bool {
    rule == "explicit.profile"
        || rule.starts_with("workspace.")
        || rule.starts_with("request.profile.")
}

fn is_family_evidence_rule(rule: &str) -> bool {
    rule == "explicit.family" || rule == "request.family" || rule.starts_with("material.family.")
}

pub fn observations_have_route_evidence(observations: &[RouteBasis]) -> bool {
    observations
        .iter()
        .any(|basis| is_profile_evidence_rule(basis.rule) || is_family_evidence_rule(basis.rule))
}

pub fn fallback_applicable(
    deterministic: &DeterministicRouteResult,
    explicit_profile: Option<&ProfileId>,
) -> bool {
    if explicit_profile.is_some_and(|profile| profile != &ProfileId::Generic) {
        return false;
    }
    deterministic.resolution == DeterministicResolution::Unknown
}

pub fn reason_allows_fallback(parse_reason: &str) -> bool {
    parse_reason == TYPED_UNKNOWN_NO_DETERMINISTIC_CANDIDATE
        || parse_reason == super::ambiguity::PARSE_REASON_CLASSIFIER_NO_CANDIDATE
}

pub fn proposal_allows_fallback(proposal: &RouteProposal) -> bool {
    proposal.selected.is_none() && reason_allows_fallback(&proposal.classifier.parse_reason)
}

pub fn candidate_for(
    proposal: &RouteProposal,
    request: &str,
    explicit_intent: Option<IntentId>,
) -> Option<RouteCandidate> {
    if !proposal_allows_fallback(proposal) {
        return None;
    }
    Some(generic_candidate(request, explicit_intent))
}

pub fn apply_fallback(
    proposal: &mut RouteProposal,
    request: &str,
    explicit_intent: Option<IntentId>,
) -> bool {
    let Some(candidate) = candidate_for(proposal, request, explicit_intent) else {
        return false;
    };
    proposal.selected = Some(candidate);
    true
}

pub fn apply_classifier_fallback(
    proposal: &mut RouteProposal,
    request: &str,
    explicit_intent: Option<IntentId>,
    explicit_profile: Option<&ProfileId>,
) -> bool {
    if explicit_profile.is_some_and(|profile| profile != &ProfileId::Generic) {
        return false;
    }
    apply_fallback(proposal, request, explicit_intent)
}

fn generic_candidate(request: &str, explicit_intent: Option<IntentId>) -> RouteCandidate {
    let intent = explicit_intent.unwrap_or_else(|| infer_intent(request));
    RouteCandidate {
        profile: ProfileId::Generic,
        intent,
        family: TaskFamilyId::Unknown,
        bases: vec![RouteBasis {
            rule: GENERIC_UNMEASURED_FALLBACK_RULE,
            observation: UNMEASURED_LABEL.to_string(),
        }],
        contract_ref: GENERIC_UNMEASURED_CONTRACT_REF,
    }
}

fn candidate_key(candidate: &RouteCandidate) -> String {
    format!(
        "{} × {} × {}",
        candidate.profile,
        candidate.intent.as_str(),
        candidate.family
    )
}

/// Build the Gate 1 proposal for a route that has no deterministic evidence:
/// the classifier is not consulted and the fallback is recorded explicitly.
pub fn fallback_proposal(
    deterministic: &DeterministicRouteResult,
    request: &str,
    provider: &str,
    model: &str,
    explicit_intent: Option<IntentId>,
) -> RouteProposal {
    let parse_reason = match deterministic.resolution {
        DeterministicResolution::Unknown => TYPED_UNKNOWN_NO_DETERMINISTIC_CANDIDATE.to_string(),
        _ => GENERIC_FALLBACK_PARSE_REASON.to_string(),
    };
    RouteProposal {
        selected: Some(generic_candidate(request, explicit_intent)),
        alternatives: deterministic.candidates.clone(),
        classifier: ClassifierProvenance {
            used: false,
            provider: provider.to_string(),
            model: model.to_string(),
            prompt_version: "generic-fallback-v1",
            candidate_keys: deterministic.candidates.iter().map(candidate_key).collect(),
            raw_response_hash: None,
            parse_reason,
        },
        status: ProposalStatus::AwaitingConfirmation,
        confirmation_required: true,
    }
}

/// Build the generic fallback candidate for a request, with the inferred/explicit intent.
pub fn generic_fallback_candidate(
    request: &str,
    explicit_intent: Option<IntentId>,
) -> RouteCandidate {
    generic_candidate(request, explicit_intent)
}

fn profile_for_family(family: TaskFamilyId) -> Option<&'static str> {
    let mut profiles = TASK_FAMILY_CATALOG
        .iter()
        .filter(|entry| entry.id == family)
        .map(|entry| entry.profile);
    let first = profiles.next()?;
    profiles.all(|profile| profile == first).then_some(first)
}

/// Selectable profiles that form a supported pair with `intent`, in catalog order.
pub fn no_word_evidence_profile_choices(
    observations: &[RouteBasis],
    intent: IntentId,
) -> Option<Vec<&'static str>> {
    if super::route::has_profile_evidence(observations)
        || !super::route::observed_families(observations).is_empty()
    {
        return None;
    }
    let profiles = supported_profile_catalog()
        .into_iter()
        .filter_map(|(profile, intents)| intents.contains(&intent.as_str()).then_some(profile))
        .collect::<Vec<_>>();
    (!profiles.is_empty()).then_some(profiles)
}

/// Every profile named in the supported pair catalog with the intents it supports.
pub fn supported_profile_catalog() -> Vec<(&'static str, Vec<&'static str>)> {
    let mut catalog: Vec<(&'static str, Vec<&'static str>)> = Vec::new();
    for &(profile, _) in super::unmeasured_route::UNMEASURED_PAIRS {
        if catalog.iter().any(|(known, _)| *known == profile) {
            continue;
        }
        let intents = super::unmeasured_route::supported_intents_for(profile);
        catalog.push((profile, intents));
    }
    catalog
}

/// Conditional `--profile` suggestion for a generic card (Issue #1622 R3): only a single profile
/// derived from family words (or the intent's supported pair when no family word exists), and
/// only when that profile forms a supported pair with the current intent.
pub fn supported_profile_suggestion(
    observations: &[RouteBasis],
    intent: IntentId,
) -> Option<&'static str> {
    if super::route::has_profile_evidence(observations) {
        return None;
    }
    let families = super::route::observed_families(observations);
    let profile = if families.is_empty() {
        match intent {
            IntentId::Create | IntentId::Fix => NEXTJS_PROFILE_ID,
            IntentId::Investigate => DATA_PROFILE_ID,
        }
    } else {
        let mut profiles = BTreeSet::new();
        for family in families {
            profiles.insert(profile_for_family(family)?);
        }
        if profiles.len() != 1 {
            return None;
        }
        profiles.into_iter().next()?
    };
    super::unmeasured_route::is_supported_unmeasured_pair(profile, intent).then_some(profile)
}

pub fn is_generic_candidate(candidate: &RouteCandidate) -> bool {
    candidate.profile == ProfileId::Generic
        && candidate.family == TaskFamilyId::Unknown
        && candidate.contract_ref == GENERIC_UNMEASURED_CONTRACT_REF
}

pub fn band_for(candidate: &RouteCandidate) -> Option<&'static BandValue> {
    is_generic_candidate(candidate).then_some(&GENERIC_UNMEASURED_BAND)
}

pub fn is_generic_profile(profile: &str) -> bool {
    crate::planner::profile_descriptor::descriptor_for_name(profile)
        .is_some_and(|descriptor| descriptor.canonical == GENERIC_PROFILE_ID)
}

pub fn is_generic_identity(identity: &ConfirmationIdentity) -> bool {
    identity.draft_manifest.is_none()
        && is_generic_profile(&identity.profile)
        && identity.contract_ref == GENERIC_UNMEASURED_CONTRACT_REF
        && identity.task_family == TaskFamilyId::Unknown.as_str()
}

/// A generic completion is unmeasured only when every structural fact says
/// the command really finished: the sheet is not full, the command reported
/// success, the stop event did not fail, and the terminal projection is a
/// completed non-failed state. Untrusted text in the request or stop reason
/// cannot reach this decision.
pub fn unmeasured_complete(
    generic_profile: bool,
    command_succeeded: bool,
    full: bool,
    event: &serde_json::Value,
) -> bool {
    if full || !generic_profile || !command_succeeded {
        return false;
    }
    let string = |key: &str, default: &'static str| {
        event
            .get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or(default)
    };
    let status = string("status", "unknown");
    let assurance = string("assurance_level", "unknown");
    let final_acceptance = string("final_acceptance_status", "not_recorded");
    event.get("ok").and_then(serde_json::Value::as_bool) != Some(false)
        && status == "completed"
        && !matches!(assurance, "failed" | "unknown")
        && final_acceptance != "failed"
}

pub const DECLARED_FULL_MEANING: &str = "the declared command passed on the final tree";

fn command_set(commands: &[String]) -> Vec<String> {
    let mut normalized = commands
        .iter()
        .map(|command| command.trim().to_string())
        .filter(|command| !command.is_empty())
        .collect::<Vec<_>>();
    normalized.sort();
    normalized
}

pub fn declared_commands_match(left: &[String], right: &[String]) -> bool {
    if left.is_empty() || right.is_empty() {
        return false;
    }
    command_set(left) == command_set(right)
}

fn event_string_list(value: Option<&serde_json::Value>) -> Vec<String> {
    value
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default()
}

pub fn event_declared_commands(event: &serde_json::Value) -> Vec<String> {
    let declared = event_string_list(event.get("declared_verify_commands"));
    if !declared.is_empty() {
        declared
    } else {
        event_string_list(event.get("commands"))
    }
}

fn event_mark(event: &serde_json::Value) -> Option<&str> {
    event
        .get("verified_mark")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|mark| !mark.is_empty())
}

pub fn declared_full_authorized(
    identity: &ConfirmationIdentity,
    event: &serde_json::Value,
    events_path: Option<&std::path::Path>,
) -> bool {
    declared_full_authorized_commands(&identity.declared_verify, event, events_path)
}

/// R14: a generic `full` needs the confirmed declaration, the same declaration
/// on the terminal event, a verified mark from #1514, and a matching mark from
/// a declared-verification result after the current request start.
pub fn declared_full_authorized_commands(
    declared: &[String],
    event: &serde_json::Value,
    events_path: Option<&std::path::Path>,
) -> bool {
    if declared.is_empty() {
        return false;
    }
    let Some(mark) = event_mark(event) else {
        return false;
    };
    let event_commands = event_declared_commands(event);
    if !declared_commands_match(declared, &event_commands) {
        return false;
    }
    let Some(path) = events_path else {
        return false;
    };
    let events = crate::eval_events::terminal_report::read_events(Some(path));
    let Some(stop_index) = events.iter().rposition(|event| {
        event.get("event").and_then(serde_json::Value::as_str) == Some("tui_command_stop")
    }) else {
        return false;
    };
    let boundary = events[..=stop_index]
        .iter()
        .rposition(|event| {
            matches!(
                event.get("event").and_then(serde_json::Value::as_str),
                Some("tui_command_start" | "run_start" | "resume_start")
            )
        })
        .map(|index| index + 1)
        .unwrap_or(0);
    let current = &events[boundary..=stop_index];
    if let Some(result) = current.iter().rev().find(|event| {
        event.get("event").and_then(serde_json::Value::as_str) == Some("declared_verify_result")
    }) {
        let result_commands = event_declared_commands(result);
        return result
            .get("commands_passed")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
            && event_mark(result) == Some(mark)
            && declared_commands_match(declared, &result_commands);
    }
    // Without a current-request result, a mark never authorizes a generic full.
    false
}

pub fn event_unmeasured_complete(
    identity: &ConfirmationIdentity,
    command_succeeded: bool,
    full: bool,
    event: &serde_json::Value,
) -> bool {
    unmeasured_complete(
        is_generic_identity(identity),
        command_succeeded,
        full,
        event,
    )
}

fn infer_intent(request: &str) -> IntentId {
    let lower = request.to_ascii_lowercase();
    let compact = lower.split_whitespace().collect::<String>();
    let has = |tokens: &[&str]| tokens.iter().any(|token| compact.contains(token));
    if has(&["修正", "直して", "repair", "fix"]) {
        IntentId::Fix
    } else if has(&[
        "調査",
        "診断",
        "原因",
        "investigate",
        "diagnose",
        "reproduce",
    ]) {
        IntentId::Investigate
    } else {
        IntentId::Create
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use clap::Parser;

    use crate::config::Config;
    use crate::providers::AssistantReply;
    use crate::state::ConversationMessage;
    use crate::tools::registry::ToolSpec;
    use crate::tui::boundary_shell::BoundaryShell;
    use crate::tui::boundary_shell::BoundaryState;
    use crate::tui::boundary_shell::acceptance::TerminalPresentation;
    use crate::tui::boundary_shell::ambiguity::{
        ClassifierProvenance, ProposalStatus, RouteProposal, propose_route,
    };
    use crate::tui::boundary_shell::confirmation::{ExecutionPins, PackSelection};
    use crate::tui::boundary_shell::locale::GateOneLocale;
    use crate::tui::boundary_shell::presentation::{
        render_gate_four, render_gate_four_with_locale, render_gate_one,
        render_gate_one_with_locale, render_gate_three,
    };
    use crate::tui::boundary_shell::route::{
        DeterministicResolution, DeterministicRouteResult, ExplicitRouteBinding, RouteRequest,
        deterministic_route,
    };
    use crate::tui::boundary_shell::sheet;
    use crate::tui::boundary_shell::unmeasured_route::is_unmeasured_identity;

    use super::*;

    #[derive(Clone)]
    struct CountingClassifier {
        response: String,
        calls: Arc<AtomicUsize>,
    }

    impl CountingClassifier {
        fn new() -> Self {
            Self::responding("unexpected")
        }

        fn responding(response: &str) -> Self {
            Self {
                response: response.to_string(),
                calls: Arc::new(AtomicUsize::new(0)),
            }
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl crate::providers::ChatClient for CountingClassifier {
        fn label(&self) -> &str {
            "counting-classifier"
        }

        fn boxed_clone(&self) -> Box<dyn crate::providers::ChatClient> {
            Box::new(self.clone())
        }

        fn chat(
            &mut self,
            _model: &str,
            _messages: &[ConversationMessage],
            _tools: &[ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<AssistantReply> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(AssistantReply::text(self.response.clone()))
        }
    }

    fn config(root: &Path) -> Config {
        let mut config = Config::from_cli(crate::cli::Cli::parse_from([
            "commandagent",
            "--cwd",
            root.to_str().unwrap(),
            "--provider",
            "ollama",
        ]))
        .unwrap();
        config.eval_events_path = Some(root.join("events.jsonl"));
        config.state_dir = root.join("state");
        config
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

    fn general_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").unwrap();
        dir
    }

    fn marked_repo(marker: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let write = |relative: &str| {
            let path = dir.path().join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "fixture").unwrap();
        };
        match marker {
            "nextjs" => {
                write("package.json");
                write("app/page.tsx");
            }
            "python-cli" => write("cli/main.py"),
            "data" => {
                write("pipeline/main.py");
                write("input.csv");
            }
            "ingest" => write("data/snapshots/events-list.html"),
            other => panic!("unknown marker {other}"),
        }
        dir
    }

    fn route_proposal_for(
        dir: &Path,
        request: &str,
        explicit: ExplicitRouteBinding,
        classifier: &mut dyn crate::providers::ChatClient,
    ) -> (DeterministicRouteResult, RouteProposal) {
        let explicit_profile = explicit.profile.clone();
        let deterministic = deterministic_route(RouteRequest {
            request,
            workspace: dir,
            explicit,
        });
        let mut proposal = if fallback_applicable(&deterministic, explicit_profile.as_ref()) {
            fallback_proposal(&deterministic, request, "stub", "stub-model", None)
        } else {
            propose_route(
                deterministic.clone(),
                request,
                "stub",
                "stub-model",
                classifier,
                &config(dir),
                &|| false,
            )
        };
        apply_classifier_fallback(&mut proposal, request, None, explicit_profile.as_ref());
        (deterministic, proposal)
    }

    fn generic_identity(
        dir: &Path,
        request: &str,
        shell: &mut BoundaryShell,
    ) -> ConfirmationIdentity {
        let mut classifier = CountingClassifier::responding(r#"{"none": true}"#);
        let (_deterministic, proposal) = route_proposal_for(
            dir,
            request,
            ExplicitRouteBinding::default(),
            &mut classifier,
        );
        let selected = proposal.selected.clone().expect("generic fallback route");
        assert!(is_generic_candidate(&selected));
        shell
            .begin_gate_one(proposal, request, dir, pins(), PackSelection::None)
            .unwrap()
            .clone()
    }

    fn dispatched_generic_shell(
        dir: &Path,
        events: &Path,
        request: &str,
    ) -> (BoundaryShell, ConfirmationIdentity) {
        let mut shell = BoundaryShell::new(dir.join("confirmations"), Some(events.to_path_buf()));
        let identity = generic_identity(dir, request, &mut shell);
        let card_hash = match shell.state() {
            BoundaryState::AwaitingConfirmation { card_hash, .. } => card_hash.clone(),
            state => panic!("unexpected state: {state:?}"),
        };
        shell.confirm(&card_hash).unwrap();
        shell.dispatch(|_| Ok("done".to_string())).unwrap();
        (shell, identity)
    }

    fn write_event(events: &Path, event: serde_json::Value) {
        std::fs::write(events, format!("{event}\n")).unwrap();
    }

    const UNKNOWN_FIX_REQUEST: &str = "Fix the pipe failure in this script";
    const UNKNOWN_CREATE_REQUEST: &str = "Create a pipe failure report";

    #[test]
    fn general_repository_ambiguous_requests_with_no_candidate_answer_get_generic() {
        for (request, expected_intent) in [
            ("Add unit tests for src/main.rs", IntentId::Create),
            ("Create a README", IntentId::Create),
            ("Fix the panic in src/main.rs", IntentId::Fix),
            ("Investigate why cargo test fails", IntentId::Investigate),
        ] {
            let dir = general_repo();
            let mut classifier = CountingClassifier::responding(r#"{"none": true}"#);
            let (deterministic, proposal) = route_proposal_for(
                dir.path(),
                request,
                ExplicitRouteBinding::default(),
                &mut classifier,
            );
            assert_eq!(
                deterministic.resolution,
                DeterministicResolution::Ambiguous,
                "{request}: {deterministic:?}"
            );
            assert_eq!(classifier.calls(), 1, "{request}");
            assert_eq!(
                proposal.classifier.parse_reason,
                super::super::ambiguity::PARSE_REASON_CLASSIFIER_NO_CANDIDATE,
                "{request}"
            );
            let selected = proposal.selected.expect("generic fallback route");
            assert!(is_generic_candidate(&selected), "{request}");
            assert_eq!(selected.intent, expected_intent, "{request}");
            assert_eq!(selected.profile, ProfileId::Generic);
        }
    }

    #[test]
    fn ambiguous_general_repository_requests_call_the_classifier_and_stop() {
        for (request, parse_reason_prefix) in [
            (
                "Add unit tests for src/main.rs",
                "typed_unknown:invalid_output",
            ),
            ("Create a README", "typed_unknown:invalid_output"),
            (
                "Fix the panic in src/main.rs",
                "typed_unknown:invalid_output",
            ),
            (
                "Investigate why cargo test fails",
                "typed_unknown:invalid_output",
            ),
        ] {
            let dir = general_repo();
            let mut classifier = CountingClassifier::new();
            let (deterministic, proposal) = route_proposal_for(
                dir.path(),
                request,
                ExplicitRouteBinding::default(),
                &mut classifier,
            );
            assert_eq!(
                deterministic.resolution,
                DeterministicResolution::Ambiguous,
                "{request}: {deterministic:?}"
            );
            assert!(!fallback_applicable(&deterministic, None), "{request}");
            assert_eq!(classifier.calls(), 1, "{request}");
            assert!(
                proposal.selected.is_none(),
                "{request}: {:?}",
                proposal.selected
            );
            assert!(
                proposal
                    .classifier
                    .parse_reason
                    .starts_with(parse_reason_prefix),
                "{request}: {}",
                proposal.classifier.parse_reason
            );
        }
    }

    #[test]
    fn unknown_route_in_general_repository_falls_back_without_consulting_classifier() {
        let dir = general_repo();
        let mut classifier = CountingClassifier::new();
        let (deterministic, proposal) = route_proposal_for(
            dir.path(),
            UNKNOWN_FIX_REQUEST,
            ExplicitRouteBinding::default(),
            &mut classifier,
        );
        assert_eq!(
            deterministic.resolution,
            DeterministicResolution::Unknown,
            "{deterministic:?}"
        );
        assert!(fallback_applicable(&deterministic, None));
        assert_eq!(classifier.calls(), 0);
        let selected = proposal.selected.expect("generic fallback route");
        assert!(is_generic_candidate(&selected));
        assert_eq!(selected.intent, IntentId::Fix);
        assert_eq!(selected.profile, ProfileId::Generic);
    }

    #[test]
    fn plain_text_request_in_general_repository_gets_generic_gate_one_card() {
        let dir = general_repo();
        let mut shell = BoundaryShell::new(dir.path().join("confirmations"), None);
        let identity = generic_identity(dir.path(), "Add unit tests for src/main.rs", &mut shell);

        assert_eq!(identity.profile, "generic");
        assert_eq!(identity.intent, "create");
        assert_eq!(identity.task_family, "unknown");
        assert_eq!(identity.contract_ref, GENERIC_UNMEASURED_CONTRACT_REF);
        assert_eq!(
            identity.contract_checks,
            vec![GENERIC_EXECUTION_HONESTY_CHECK]
        );
        assert_eq!(identity.band_denominator, 0);
        assert_eq!(identity.band_rate, UNMEASURED_LABEL);
        assert_eq!(identity.pack, PackSelection::None);
        assert_eq!(identity.route_bases, vec!["generic.fallback=未計測"]);
        assert!(is_unmeasured_identity(&identity));
        assert!(is_generic_identity(&identity));

        let card = render_gate_one(
            &identity,
            &crate::planner::pack::catalog::PackLocator::new(env!("CARGO_MANIFEST_DIR")),
        )
        .unwrap();
        assert!(card.contains(GENERIC_GATE_ONE_NOTICE), "{card}");
        assert!(card.contains("generic"), "{card}");
        assert!(card.contains("未計測"), "{card}");
        assert!(card.contains(GENERIC_EXECUTION_HONESTY_CHECK), "{card}");
        assert!(card.contains("追加の検証パック: 選択なし"), "{card}");
    }

    #[test]
    fn classifier_failures_and_unregistered_outputs_do_not_fall_back() {
        let dir = general_repo();
        // A closed profile/intent with an invented family is accepted as unmeasured.
        let mut classifier = CountingClassifier::responding(
            r#"{"profile":"ingest","intent":"create","family":"invented"}"#,
        );
        let (_deterministic, proposal) = route_proposal_for(
            dir.path(),
            "Add unit tests for src/main.rs",
            ExplicitRouteBinding::default(),
            &mut classifier,
        );
        assert_eq!(classifier.calls(), 1);
        assert_eq!(
            proposal.selected.as_ref().map(|candidate| candidate.family),
            Some(TaskFamilyId::Unknown)
        );
        for response in [
            "I choose list",
            r#"{"none": false}"#,
            r#"{"none": true, "profile": "ingest", "intent": "create", "family": "list"}"#,
            r#"{"profile":"ingest","intent":"create","family":"list","confidence":1}"#,
        ] {
            let mut classifier = CountingClassifier::responding(response);
            let (_deterministic, proposal) = route_proposal_for(
                dir.path(),
                "Add unit tests for src/main.rs",
                ExplicitRouteBinding::default(),
                &mut classifier,
            );
            assert_eq!(classifier.calls(), 1, "{response}");
            assert!(
                proposal.selected.is_none(),
                "{response}: {:?}",
                proposal.selected
            );
            assert!(
                proposal
                    .classifier
                    .parse_reason
                    .starts_with("typed_unknown:"),
                "{response}: {}",
                proposal.classifier.parse_reason
            );
            assert_ne!(
                proposal.classifier.parse_reason,
                super::super::ambiguity::PARSE_REASON_CLASSIFIER_NO_CANDIDATE,
                "{response}"
            );
        }

        #[derive(Clone)]
        struct FailingClassifier {
            calls: Arc<AtomicUsize>,
        }
        impl crate::providers::ChatClient for FailingClassifier {
            fn label(&self) -> &str {
                "failing-classifier"
            }
            fn boxed_clone(&self) -> Box<dyn crate::providers::ChatClient> {
                Box::new(self.clone())
            }
            fn chat(
                &mut self,
                _model: &str,
                _messages: &[ConversationMessage],
                _tools: &[ToolSpec],
                _native_tools_enabled: bool,
            ) -> anyhow::Result<AssistantReply> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                anyhow::bail!("provider is down")
            }
        }
        let mut classifier = FailingClassifier {
            calls: Arc::new(AtomicUsize::new(0)),
        };
        let (_deterministic, proposal) = route_proposal_for(
            dir.path(),
            "Add unit tests for src/main.rs",
            ExplicitRouteBinding::default(),
            &mut classifier,
        );
        assert!(classifier.calls.load(Ordering::SeqCst) >= 1);
        assert!(proposal.selected.is_none());
        assert!(
            proposal
                .classifier
                .parse_reason
                .starts_with("typed_unknown:classifier_error"),
            "{}",
            proposal.classifier.parse_reason
        );
    }

    #[test]
    fn explicit_non_generic_profile_is_never_downgraded_to_generic() {
        let dir = general_repo();
        let request = UNKNOWN_FIX_REQUEST;
        let explicit = ExplicitRouteBinding {
            profile: Some(ProfileId::PythonCli),
            ..ExplicitRouteBinding::default()
        };
        let deterministic = deterministic_route(RouteRequest {
            request,
            workspace: dir.path(),
            explicit: explicit.clone(),
        });
        assert_eq!(deterministic.resolution, DeterministicResolution::Unknown);
        assert!(!fallback_applicable(
            &deterministic,
            Some(&ProfileId::PythonCli)
        ));
        let mut classifier = CountingClassifier::new();
        let (_, proposal) = route_proposal_for(dir.path(), request, explicit, &mut classifier);
        assert_eq!(classifier.calls(), 0);
        assert!(proposal.selected.is_none());

        let fallback_deterministic = deterministic_route(RouteRequest {
            request,
            workspace: dir.path(),
            explicit: ExplicitRouteBinding::default(),
        });
        assert_eq!(
            fallback_deterministic.resolution,
            DeterministicResolution::Unknown
        );
        assert!(fallback_applicable(&fallback_deterministic, None));
    }

    #[test]
    fn contradictory_explicit_binding_never_falls_back_to_generic() {
        let dir = tempfile::tempdir().unwrap();
        let snapshot = dir.path().join("data/snapshots/events-list.html");
        std::fs::create_dir_all(snapshot.parent().unwrap()).unwrap();
        std::fs::write(&snapshot, "fixture").unwrap();
        let deterministic = deterministic_route(RouteRequest {
            request: "CLIを作成してください",
            workspace: dir.path(),
            explicit: ExplicitRouteBinding {
                profile: Some(ProfileId::PythonCli),
                intent: Some(IntentId::Create),
                family: Some(TaskFamilyId::Stats),
            },
        });
        assert_eq!(
            deterministic.resolution,
            DeterministicResolution::ContradictoryExplicitBinding
        );
        assert!(!fallback_applicable(&deterministic, None));
        assert!(!fallback_applicable(
            &deterministic,
            Some(&ProfileId::PythonCli)
        ));
        let mut proposal = propose_route(
            deterministic,
            "CLIを作成してください",
            "stub",
            "stub-model",
            &mut CountingClassifier::new(),
            &config(dir.path()),
            &|| false,
        );
        assert_eq!(
            proposal.classifier.parse_reason,
            "typed_unknown:contradictory_explicit_binding"
        );
        assert!(!apply_fallback(
            &mut proposal,
            "CLIを作成してください",
            None
        ));
        assert!(proposal.selected.is_none());

        let mut shell = BoundaryShell::new(dir.path().join("confirmations"), None);
        let error = shell
            .begin_gate_one(
                proposal,
                "CLIを作成してください",
                dir.path(),
                pins(),
                PackSelection::None,
            )
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("typed unknown route requires human correction"),
            "{error}"
        );
    }

    #[test]
    fn other_typed_unknown_reasons_never_fall_back_to_generic() {
        for reason in [
            "typed_unknown:classifier_error:boom",
            "typed_unknown:invalid_output:bad json",
            "typed_unknown:unregistered_candidate",
            "typed_unknown:contradictory_explicit_binding",
            "typed_unknown:future_reason",
        ] {
            let mut proposal = RouteProposal {
                selected: None,
                alternatives: Vec::new(),
                classifier: ClassifierProvenance {
                    used: true,
                    provider: "stub".to_string(),
                    model: "stub-model".to_string(),
                    prompt_version: "fixture",
                    candidate_keys: Vec::new(),
                    raw_response_hash: None,
                    parse_reason: reason.to_string(),
                },
                status: ProposalStatus::AwaitingConfirmation,
                confirmation_required: true,
            };
            assert!(!proposal_allows_fallback(&proposal), "{reason}");
            assert!(candidate_for(&proposal, "Create a README", None).is_none());
            assert!(!apply_fallback(&mut proposal, "Create a README", None));
            assert!(proposal.selected.is_none());
        }
    }

    #[test]
    fn classifier_no_candidate_is_allowed_only_without_explicit_non_generic_profile() {
        let mut proposal = RouteProposal {
            selected: None,
            alternatives: Vec::new(),
            classifier: ClassifierProvenance {
                used: true,
                provider: "stub".to_string(),
                model: "stub-model".to_string(),
                prompt_version: "fixture",
                candidate_keys: Vec::new(),
                raw_response_hash: None,
                parse_reason: super::super::ambiguity::PARSE_REASON_CLASSIFIER_NO_CANDIDATE
                    .to_string(),
            },
            status: ProposalStatus::AwaitingConfirmation,
            confirmation_required: true,
        };
        assert!(reason_allows_fallback(
            super::super::ambiguity::PARSE_REASON_CLASSIFIER_NO_CANDIDATE
        ));
        assert!(!apply_classifier_fallback(
            &mut proposal,
            "Create a README",
            None,
            Some(&ProfileId::PythonCli)
        ));
        assert!(proposal.selected.is_none());
        assert!(apply_classifier_fallback(
            &mut proposal,
            "Create a README",
            None,
            None
        ));
        assert!(proposal.selected.as_ref().is_some_and(is_generic_candidate));
    }

    #[test]
    fn marked_profile_repositories_keep_their_routing() {
        for (marker, expected) in [
            ("nextjs", "nextjs"),
            ("python-cli", "python-cli"),
            ("data", "data"),
            ("ingest", "ingest"),
        ] {
            let dir = marked_repo(marker);
            let mut classifier = CountingClassifier::new();
            let (deterministic, proposal) = route_proposal_for(
                dir.path(),
                "Create something small",
                ExplicitRouteBinding::default(),
                &mut classifier,
            );
            assert_ne!(
                deterministic.resolution,
                DeterministicResolution::Unknown,
                "{marker}"
            );
            assert!(
                observations_have_route_evidence(&deterministic.observations),
                "{marker}: {:?}",
                deterministic.observations
            );
            assert!(!fallback_applicable(&deterministic, None), "{marker}");
            assert!(
                proposal
                    .selected
                    .as_ref()
                    .is_none_or(|candidate| !is_generic_candidate(candidate)),
                "{marker}"
            );
            if let Some(selected) = proposal.selected.as_ref() {
                assert_eq!(selected.profile.as_str(), expected, "{marker}");
            }
        }
    }

    #[test]
    fn fix_intent_takes_precedence_over_build_wording() {
        let empty = DeterministicRouteResult {
            resolution: DeterministicResolution::Unknown,
            candidates: Vec::new(),
            observations: Vec::new(),
            inventory_omitted: 0,
            words_read: Vec::new(),
        };
        for (request, expected) in [
            ("Fix the build error", IntentId::Fix),
            ("Investigate the build failure", IntentId::Investigate),
            ("Create a helper", IntentId::Create),
        ] {
            let proposal = fallback_proposal(&empty, request, "stub", "stub-model", None);
            assert_eq!(proposal.selected.unwrap().intent, expected, "{request}");
        }
    }

    #[test]
    fn generic_completion_keeps_full_false_and_starts_a_fresh_gate_one() {
        let dir = general_repo();
        let events = dir.path().join("events.jsonl");
        let requested = UNKNOWN_CREATE_REQUEST;
        let (mut shell, identity) = dispatched_generic_shell(dir.path(), &events, requested);

        // Even an event stream that would look like a full profile acceptance
        // must not inflate a generic run.
        write_event(
            &events,
            serde_json::json!({
                "event": "tui_command_stop",
                "effective_profile": "generic",
                "status": "completed",
                "ok": true,
                "assurance_level": "full",
                "final_acceptance_status": "full",
                "runtime_acceptance_status": "pass",
                "release_gate_status": "pass",
            }),
        );
        let (generated, unmeasured_complete) =
            sheet::generate_with_outcome(&identity, Some(&events), true).unwrap();
        assert!(!generated.full);
        assert!(unmeasured_complete);
        assert!(!generated.markdown.contains("- Assurance: full"));
        assert!(generated.markdown.contains("- Assurance: static"));
        let terminal = shell
            .present_terminal_with_unmeasured_complete(
                generated.markdown.clone(),
                generated.full,
                generated.section5.clone(),
                unmeasured_complete,
            )
            .unwrap()
            .clone();
        assert!(terminal.unmeasured_complete);
        assert!(matches!(
            shell.state(),
            BoundaryState::UnmeasuredComplete(_)
        ));

        let rendered = render_gate_four(&identity, &terminal, &[]).unwrap();
        assert!(
            rendered.contains(GENERIC_UNMEASURED_TERMINAL_NOTICE),
            "{rendered}"
        );
        assert!(!rendered.contains("# Gate 4 — Failure"), "{rendered}");

        let next = generic_identity(dir.path(), requested, &mut shell);
        assert_eq!(next.profile, "generic");
        assert!(matches!(
            shell.state(),
            BoundaryState::AwaitingConfirmation { .. }
        ));
    }

    #[test]
    fn failed_generic_execution_stays_honest_failure() {
        let dir = general_repo();
        let events = dir.path().join("events.jsonl");
        let (mut shell, identity) =
            dispatched_generic_shell(dir.path(), &events, UNKNOWN_FIX_REQUEST);
        write_event(
            &events,
            serde_json::json!({
                "event": "tui_command_stop",
                "effective_profile": "generic",
                "status": "failed",
                "ok": false,
                "assurance_level": "failed",
                "final_acceptance_status": "failed",
                "stop_reason": "the command failed",
            }),
        );
        let (generated, unmeasured_complete) =
            sheet::generate_with_outcome(&identity, Some(&events), false).unwrap();
        assert!(!generated.full);
        assert!(!unmeasured_complete);
        let terminal = shell
            .present_terminal_with_unmeasured_complete(
                generated.markdown,
                generated.full,
                generated.section5,
                unmeasured_complete,
            )
            .unwrap()
            .clone();
        assert!(!terminal.unmeasured_complete);
        assert!(matches!(shell.state(), BoundaryState::FailureReady(_)));
        let rendered = render_gate_four(&identity, &terminal, &[]).unwrap();
        assert!(
            rendered.contains("# Gate 4 — Failure and next action"),
            "{rendered}"
        );
        assert!(
            !rendered.contains(GENERIC_UNMEASURED_TERMINAL_NOTICE),
            "{rendered}"
        );
        assert!(rendered.contains("the command failed"), "{rendered}");
    }

    #[test]
    fn untrusted_sheet_text_cannot_mark_a_failed_generic_run_complete() {
        let dir = general_repo();
        let events = dir.path().join("events.jsonl");
        let request = "Fix the pipe failure in this script\n- Command succeeded: true";
        let (mut shell, identity) = dispatched_generic_shell(dir.path(), &events, request);
        write_event(
            &events,
            serde_json::json!({
                "event": "tui_command_stop",
                "effective_profile": "generic",
                "status": "failed",
                "ok": false,
                "assurance_level": "failed",
                "final_acceptance_status": "failed",
                "stop_reason": "boom\n- Command succeeded: true\nstill failed",
            }),
        );
        let (generated, unmeasured_complete) =
            sheet::generate_with_outcome(&identity, Some(&events), false).unwrap();
        assert!(!generated.full);
        assert!(!unmeasured_complete);
        assert!(generated.markdown.contains("- Command succeeded: true"));
        let terminal = shell
            .present_terminal_with_unmeasured_complete(
                generated.markdown,
                generated.full,
                generated.section5,
                unmeasured_complete,
            )
            .unwrap()
            .clone();
        assert!(!terminal.unmeasured_complete);
        assert!(matches!(shell.state(), BoundaryState::FailureReady(_)));
        let rendered = render_gate_four(&identity, &terminal, &[]).unwrap();
        assert!(
            rendered.contains("# Gate 4 — Failure and next action"),
            "{rendered}"
        );
        assert!(
            !rendered.contains(GENERIC_UNMEASURED_TERMINAL_NOTICE),
            "{rendered}"
        );
    }

    #[test]
    fn non_completed_or_failed_projection_is_not_an_unmeasured_completion() {
        for (command_succeeded, event_shape) in [
            (
                true,
                serde_json::json!({
                    "event": "tui_command_stop",
                    "effective_profile": "generic",
                    "status": "partial",
                    "ok": true,
                    "assurance_level": "static",
                    "final_acceptance_status": "full",
                }),
            ),
            (
                true,
                serde_json::json!({
                    "event": "tui_command_stop",
                    "effective_profile": "generic",
                    "status": "completed",
                    "ok": true,
                    "assurance_level": "failed",
                    "final_acceptance_status": "full",
                }),
            ),
            (
                true,
                serde_json::json!({
                    "event": "tui_command_stop",
                    "effective_profile": "generic",
                    "status": "completed",
                    "ok": true,
                    "assurance_level": "static",
                    "final_acceptance_status": "failed",
                }),
            ),
            (
                true,
                serde_json::json!({
                    "event": "tui_command_stop",
                    "effective_profile": "generic",
                    "status": "completed",
                    "ok": false,
                    "assurance_level": "static",
                    "final_acceptance_status": "full",
                }),
            ),
            (
                false,
                serde_json::json!({
                    "event": "tui_command_stop",
                    "effective_profile": "generic",
                    "status": "completed",
                    "ok": true,
                    "assurance_level": "static",
                    "final_acceptance_status": "full",
                }),
            ),
        ] {
            let dir = general_repo();
            let events = dir.path().join("events.jsonl");
            let (mut shell, identity) =
                dispatched_generic_shell(dir.path(), &events, UNKNOWN_CREATE_REQUEST);
            write_event(&events, event_shape.clone());
            assert!(!unmeasured_complete(
                true,
                command_succeeded,
                false,
                &event_shape
            ));
            let (generated, unmeasured) =
                sheet::generate_with_outcome(&identity, Some(&events), command_succeeded).unwrap();
            assert!(!unmeasured, "{event_shape}");
            let terminal = shell
                .present_terminal_with_unmeasured_complete(
                    generated.markdown,
                    generated.full,
                    generated.section5,
                    unmeasured,
                )
                .unwrap()
                .clone();
            assert!(matches!(shell.state(), BoundaryState::FailureReady(_)));
            let rendered = render_gate_four(&identity, &terminal, &[]).unwrap();
            assert!(
                rendered.contains("# Gate 4 — Failure and next action"),
                "{rendered}"
            );
        }
    }

    #[test]
    fn boundary_shell_refuses_generic_pack_directive_and_full_presentation() {
        let dir = general_repo();
        let events = dir.path().join("events.jsonl");
        let (mut shell, identity) =
            dispatched_generic_shell(dir.path(), &events, UNKNOWN_FIX_REQUEST);
        let error = shell
            .present_terminal("# full sheet".to_string(), true, None)
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("cannot be presented as a full acceptance"),
            "{error}"
        );
        write_event(
            &events,
            serde_json::json!({
                "event": "tui_command_stop",
                "effective_profile": "generic",
                "status": "failed",
                "ok": false,
                "assurance_level": "failed",
                "final_acceptance_status": "failed",
                "stop_reason": "failed",
            }),
        );
        let (generated, unmeasured) =
            sheet::generate_with_outcome(&identity, Some(&events), false).unwrap();
        shell
            .present_terminal_with_unmeasured_complete(
                generated.markdown,
                generated.full,
                generated.section5,
                unmeasured,
            )
            .unwrap();
        assert!(matches!(shell.state(), BoundaryState::FailureReady(_)));

        let error = shell
            .begin_pack_change(&identity, PackSelection::None)
            .unwrap_err();
        assert!(
            error.to_string().contains(GENERIC_SHELL_PACK_MESSAGE),
            "{error}"
        );
        let error = shell.begin_directive("repair", "run-001", 1).unwrap_err();
        assert!(
            error.to_string().contains(GENERIC_DIRECTIVE_SHELL_MESSAGE),
            "{error}"
        );
        let error = shell
            .restore_directive_proposal("sha256:fixture")
            .unwrap_err();
        assert!(
            error.to_string().contains(GENERIC_DIRECTIVE_SHELL_MESSAGE),
            "{error}"
        );
    }

    #[test]
    fn restore_latest_terminal_restores_generic_completion_and_failure_honestly() {
        for (event, expected_complete) in [
            (
                serde_json::json!({
                    "event": "tui_command_stop",
                    "effective_profile": "generic",
                    "status": "completed",
                    "ok": true,
                    "assurance_level": "static",
                    "final_acceptance_status": "full_success",
                }),
                true,
            ),
            (
                serde_json::json!({
                    "event": "tui_command_stop",
                    "effective_profile": "generic",
                    "status": "failed",
                    "ok": false,
                    "assurance_level": "failed",
                    "final_acceptance_status": "failed",
                    "stop_reason": "failed",
                }),
                false,
            ),
        ] {
            let dir = general_repo();
            let events = dir.path().join("events.jsonl");
            let confirmations = dir.path().join("confirmations");
            let mut first = BoundaryShell::new(confirmations.clone(), Some(events.clone()));
            let identity = generic_identity(dir.path(), UNKNOWN_CREATE_REQUEST, &mut first);
            let card_hash = match first.state() {
                BoundaryState::AwaitingConfirmation { card_hash, .. } => card_hash.clone(),
                state => panic!("unexpected state: {state:?}"),
            };
            first.confirm(&card_hash).unwrap();
            write_event(&events, event.clone());

            let mut resumed = BoundaryShell::new(confirmations, Some(events));
            let restored = resumed.restore_latest_terminal().unwrap().unwrap();
            assert_eq!(restored.profile, identity.profile);
            if expected_complete {
                match resumed.state() {
                    BoundaryState::UnmeasuredComplete(terminal) => {
                        assert!(terminal.unmeasured_complete)
                    }
                    state => panic!("unexpected state: {state:?}"),
                }
            } else {
                match resumed.state() {
                    BoundaryState::FailureReady(terminal) => {
                        assert!(!terminal.unmeasured_complete)
                    }
                    state => panic!("unexpected state: {state:?}"),
                }
            }
        }
    }

    #[test]
    fn render_gate_three_rejects_generic_identity() {
        let dir = general_repo();
        let mut shell = BoundaryShell::new(dir.path().join("confirmations"), None);
        let identity = generic_identity(dir.path(), UNKNOWN_CREATE_REQUEST, &mut shell);
        let terminal = TerminalPresentation::new(
            identity.card_hash().unwrap(),
            "# sheet".to_string(),
            true,
            None,
        )
        .unwrap();
        let error = render_gate_three(&identity, &terminal).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("generic runs have no Gate 3 acceptance"),
            "{error}"
        );
    }

    #[test]
    fn english_locale_renders_generic_card_and_terminal_summary() {
        let dir = general_repo();
        let events = dir.path().join("events.jsonl");
        let mut shell = BoundaryShell::new(dir.path().join("confirmations"), Some(events.clone()));
        let identity = generic_identity(dir.path(), UNKNOWN_CREATE_REQUEST, &mut shell);
        let locator = crate::planner::pack::catalog::PackLocator::new(dir.path());

        let full = render_gate_one_with_locale(&identity, &locator, GateOneLocale::En).unwrap();
        for required in [
            "# Gate 1 — Confirmation before execution",
            "- Request: Create a pipe failure report",
            "- Work: Create a new feature (create): generic (generic) / unknown (unknown)",
            "- Profile: generic (unmeasured)",
            "- Generic profile (unmeasured) has no profile-specific automatic acceptance contract",
            "generic_execution_honesty — Execution honesty:",
            "0 of 0 (unmeasured)",
            "- Passing condition: Without a profile-specific acceptance contract, assurance stays unverified/static even when commands succeed",
        ] {
            assert!(full.contains(required), "missing {required:?}: {full}");
        }
        assert!(!full.contains("未計測"), "{full}");

        let compact =
            crate::tui::boundary_shell::compact_presentation::render_gate_one_compact_with_locale(
                &identity,
                &locator,
                None,
                GateOneLocale::En,
            )
            .unwrap();
        for required in [
            "# Gate 1 — Confirmation before execution (summary)",
            "- Profile: generic / unmeasured",
            "- Required check: generic_execution_honesty — Execution honesty:",
            "- Confirm: [y] run / [n] cancel / [/detail] details",
        ] {
            assert!(
                compact.contains(required),
                "missing {required:?}: {compact}"
            );
        }
        assert!(!compact.contains("未計測"), "{compact}");

        let card_hash = match shell.state() {
            BoundaryState::AwaitingConfirmation { card_hash, .. } => card_hash.clone(),
            state => panic!("unexpected state: {state:?}"),
        };
        shell.confirm(&card_hash).unwrap();
        shell.dispatch(|_| Ok("done".to_string())).unwrap();
        write_event(
            &events,
            serde_json::json!({
                "event": "tui_command_stop",
                "effective_profile": "generic",
                "status": "completed",
                "ok": true,
                "assurance_level": "static",
                "final_acceptance_status": "full_success",
            }),
        );
        let (generated, unmeasured_complete) =
            sheet::generate_with_outcome(&identity, Some(&events), true).unwrap();
        let terminal = shell
            .present_terminal_with_unmeasured_complete(
                generated.markdown,
                generated.full,
                generated.section5,
                unmeasured_complete,
            )
            .unwrap()
            .clone();
        let rendered =
            render_gate_four_with_locale(&identity, &terminal, &[], GateOneLocale::En).unwrap();
        assert!(
            rendered.contains(
                "Execution complete (generic / no dedicated verification contract, assurance level: unverified/static)"
            ),
            "{rendered}"
        );
        assert!(
            rendered.contains(
                "Confirmed Full meaning: Without a profile-specific acceptance contract, assurance stays unverified/static even when commands succeed"
            ),
            "{rendered}"
        );
        assert!(
            !rendered.contains(GENERIC_UNMEASURED_TERMINAL_NOTICE),
            "{rendered}"
        );
    }

    #[test]
    fn profile_suggestion_uses_supported_pairs_only_and_never_guesses_between_profiles() {
        let basis = |family: &str| RouteBasis {
            rule: "request.family",
            observation: family.to_string(),
        };
        let create = IntentId::Create;
        assert_eq!(
            super::supported_profile_suggestion(&[], create),
            Some("nextjs")
        );
        assert_eq!(
            super::supported_profile_suggestion(&[basis("generic")], create),
            Some("python-cli")
        );
        assert_eq!(
            super::supported_profile_suggestion(&[basis("generic")], IntentId::Fix),
            None,
            "python-cli × fix is unsupported"
        );
        assert_eq!(
            super::supported_profile_suggestion(&[basis("schema")], IntentId::Fix),
            None,
            "data × fix is unsupported"
        );
        assert_eq!(
            super::supported_profile_suggestion(&[basis("list"), basis("quiz")], create),
            None,
            "family words pointing to two profiles suggest none"
        );
        assert_eq!(
            super::supported_profile_suggestion(&[], IntentId::Investigate),
            Some("data")
        );
    }

    #[test]
    fn profile_evidence_prevents_profile_suggestion() {
        let dir = tempfile::tempdir().unwrap();
        for (request, intent) in [
            ("Fix the CLI", IntentId::Fix),
            ("Fix the csv parser", IntentId::Fix),
            ("Investigate the CLI", IntentId::Investigate),
        ] {
            let deterministic = deterministic_route(RouteRequest {
                request,
                workspace: dir.path(),
                explicit: ExplicitRouteBinding::default(),
            });
            assert!(
                super::super::route::has_profile_evidence(&deterministic.observations),
                "{request}: {:?}",
                deterministic.observations
            );
            assert_eq!(
                super::supported_profile_suggestion(&deterministic.observations, intent),
                None,
                "{request}"
            );
        }
    }
}
