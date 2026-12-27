//! One shared Gate 1 route entry for the REPL and the GUI (Issue #1622).

use std::collections::BTreeSet;

use crate::planner::adjudication::contract::IntentId;
use crate::planner::profile::ProfileId;

use super::ambiguity::{self, RouteProposal};
use super::family_catalog::TASK_FAMILY_CATALOG;
use super::generic_route;
use super::route::{
    self, DeterministicResolution, DeterministicRouteResult, RouteBasis, RouteCandidate,
};
use super::route_refusal::{RouteRefusal, RouteRefusalReason};
use super::unmeasured_route;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateOneSurface {
    Repl,
    Gui,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateOneRouteResolution {
    Selected {
        candidate: RouteCandidate,
        unmeasured: bool,
        classifier_length_retry: bool,
    },
    GenericFallback {
        empty_model: bool,
        classifier_length_retry: bool,
    },
    NeedsClassifier,
    Refused(RouteRefusal),
}

fn candidate_key(candidate: &RouteCandidate) -> String {
    format!(
        "{} × {} × {}",
        candidate.profile,
        candidate.intent.as_str(),
        candidate.family
    )
}

fn supported_choices() -> Vec<String> {
    unmeasured_route::supported_pairs_description()
        .split(", ")
        .map(str::to_string)
        .collect()
}

fn refusal(
    deterministic: &DeterministicRouteResult,
    reason: RouteRefusalReason,
    classifier_length_retry: bool,
) -> RouteRefusal {
    let choices = if deterministic.candidates.is_empty() {
        supported_choices()
    } else {
        deterministic
            .candidates
            .iter()
            .map(candidate_key)
            .collect::<Vec<_>>()
    };
    let profile_evidence = route::profile_evidence_profiles(&deterministic.observations);
    let profile = (profile_evidence.len() == 1)
        .then(|| profile_evidence.into_iter().next())
        .flatten();
    let intent = route::settled_intent(&deterministic.observations).map(IntentId::as_str);
    let task_family = deterministic
        .candidates
        .first()
        .map(|candidate| candidate.family.as_str().to_string())
        .or_else(|| Some("unknown".to_string()));
    RouteRefusal {
        reason,
        words_read: deterministic.words_read.clone(),
        choices,
        profile: profile.map(|value| value.to_string()),
        intent: intent.map(str::to_string),
        task_family,
        classifier_length_retry,
    }
}

fn classifier_error_timed_out(error: &str) -> bool {
    crate::provider_call::is_scoped_timeout(
        crate::provider_call::ProviderCallScope::PlannerStep,
        error,
    ) || {
        let lower = error.to_ascii_lowercase();
        lower.contains("timed out") || lower.contains("timeout")
    }
}

fn refusal_reason_from_parse_reason(parse_reason: &str) -> RouteRefusalReason {
    const PREFIX: &str = "typed_unknown:";
    if parse_reason == ambiguity::PARSE_REASON_CLASSIFIER_NO_CANDIDATE {
        return RouteRefusalReason::None;
    }
    let Some(rest) = parse_reason.strip_prefix(PREFIX) else {
        return match parse_reason {
            "cancelled" => RouteRefusalReason::Cancelled,
            "provider_error" => RouteRefusalReason::ProviderError,
            "outside_list" => RouteRefusalReason::OutsideList,
            "none" => RouteRefusalReason::None,
            "invalid_shape" => RouteRefusalReason::InvalidShape,
            "contradiction" => RouteRefusalReason::Contradiction,
            "unsupported_pair" => RouteRefusalReason::UnsupportedPair,
            value
                if value == "provider_response_limit"
                    || value.starts_with("provider_response_limit:") =>
            {
                RouteRefusalReason::ResponseLimit
            }
            value if value == "aborted_by_user" || value.starts_with("aborted_by_user:") => {
                RouteRefusalReason::Cancelled
            }
            _ => RouteRefusalReason::Unsettled,
        };
    };
    match rest {
        "empty_length" => return RouteRefusalReason::EmptyLength,
        "empty_output" => return RouteRefusalReason::Empty,
        "unregistered_candidate" => return RouteRefusalReason::OutsideList,
        "contradictory_explicit_binding" => return RouteRefusalReason::Contradiction,
        "invalid_output" => return RouteRefusalReason::InvalidShape,
        "classifier_error" => return RouteRefusalReason::ProviderError,
        "no_deterministic_candidate" => return RouteRefusalReason::Unsettled,
        _ => {}
    }
    if let Some(error) = rest.strip_prefix("classifier_error:") {
        if error == "provider_response_limit" || error.starts_with("provider_response_limit:") {
            return RouteRefusalReason::ResponseLimit;
        }
        if error == "aborted_by_user" || error.starts_with("aborted_by_user:") {
            return RouteRefusalReason::Cancelled;
        }
        if classifier_error_timed_out(error) {
            return RouteRefusalReason::ProviderTimeout;
        }
        return RouteRefusalReason::ProviderError;
    }
    if rest == "invalid_output" || rest.starts_with("invalid_output:") {
        return RouteRefusalReason::InvalidShape;
    }
    if rest == "provider_response_limit" || rest.starts_with("provider_response_limit:") {
        return RouteRefusalReason::ResponseLimit;
    }
    if rest == "aborted_by_user" || rest.starts_with("aborted_by_user:") {
        return RouteRefusalReason::Cancelled;
    }
    RouteRefusalReason::Unsettled
}

fn pair_families(profile: &str, intent: IntentId) -> BTreeSet<super::family_catalog::TaskFamilyId> {
    let canonical = route::canonical_profile_name(profile);
    TASK_FAMILY_CATALOG
        .iter()
        .filter(|entry| entry.profile == canonical && entry.intent == intent)
        .map(|entry| entry.id)
        .collect()
}

fn selected_unmeasured(
    deterministic: &DeterministicRouteResult,
    profile: ProfileId,
    intent: IntentId,
) -> Option<RouteCandidate> {
    unmeasured_route::candidate_for_pair(&profile, intent, &deterministic.observations)
}

fn resolver_without_model(
    deterministic: &DeterministicRouteResult,
    explicit_profile: Option<&ProfileId>,
    surface: GateOneSurface,
) -> GateOneRouteResolution {
    if deterministic.resolution == DeterministicResolution::Unique
        && let Some(candidate) = deterministic.candidates.first().cloned()
    {
        return GateOneRouteResolution::Selected {
            candidate,
            unmeasured: false,
            classifier_length_retry: false,
        };
    }
    let profiles = route::profile_evidence_profiles(&deterministic.observations);
    if profiles.len() == 1
        && let Some(candidate) = unmeasured_route::candidate_for(deterministic)
    {
        return GateOneRouteResolution::Selected {
            candidate,
            unmeasured: true,
            classifier_length_retry: false,
        };
    }
    if surface == GateOneSurface::Gui {
        let reason =
            if deterministic.resolution == DeterministicResolution::ContradictoryExplicitBinding {
                RouteRefusalReason::Contradiction
            } else {
                RouteRefusalReason::Unsettled
            };
        return GateOneRouteResolution::Refused(refusal(deterministic, reason, false));
    }
    if deterministic.resolution == DeterministicResolution::ContradictoryExplicitBinding {
        return GateOneRouteResolution::Refused(refusal(
            deterministic,
            RouteRefusalReason::Contradiction,
            false,
        ));
    }
    let observed_families = route::observed_families(&deterministic.observations);
    let profile_evidence = route::profile_evidence_profiles(&deterministic.observations);
    if profile_evidence.len() == 1
        && let Some(intent) = route::settled_intent(&deterministic.observations)
    {
        let profile_name = profile_evidence.iter().next().expect("one profile").clone();
        let profile = ProfileId::parse(&profile_name);
        if unmeasured_route::is_supported_unmeasured_pair(&profile_name, intent) {
            // D/D/X (two observed families of the same pair) or a foreign family with settled
            // profile+intent both show the truthful unmeasured candidate in the REPL.
            let belongs = pair_families(&profile_name, intent);
            let foreign = !observed_families.is_empty()
                && observed_families
                    .iter()
                    .all(|family| !belongs.contains(family));
            let multiple = observed_families.len() > 1;
            if (foreign || multiple)
                && !observed_families.is_empty()
                && let Some(candidate) = selected_unmeasured(deterministic, profile, intent)
            {
                return GateOneRouteResolution::Selected {
                    candidate,
                    unmeasured: true,
                    classifier_length_retry: false,
                };
            }
        } else if explicit_profile.is_some_and(|profile| profile != &ProfileId::Generic) {
            return GateOneRouteResolution::Refused(refusal(
                deterministic,
                RouteRefusalReason::UnsupportedPair,
                false,
            ));
        }
    }
    if deterministic.resolution == DeterministicResolution::Unknown
        && generic_route::fallback_applicable(deterministic, explicit_profile)
    {
        return GateOneRouteResolution::GenericFallback {
            empty_model: false,
            classifier_length_retry: false,
        };
    }
    if explicit_profile.is_some_and(|profile| profile != &ProfileId::Generic)
        && deterministic.resolution == DeterministicResolution::Unknown
        && route::settled_intent(&deterministic.observations).is_some()
    {
        return GateOneRouteResolution::Refused(refusal(
            deterministic,
            RouteRefusalReason::UnsupportedPair,
            false,
        ));
    }
    GateOneRouteResolution::NeedsClassifier
}

fn resolver_with_model(
    deterministic: &DeterministicRouteResult,
    explicit_profile: Option<&ProfileId>,
    proposal: &RouteProposal,
) -> GateOneRouteResolution {
    let (base_reason, retried) =
        ambiguity::strip_length_retry_flag(&proposal.classifier.parse_reason);
    if deterministic.resolution == DeterministicResolution::ContradictoryExplicitBinding {
        return GateOneRouteResolution::Refused(refusal(
            deterministic,
            RouteRefusalReason::Contradiction,
            retried,
        ));
    }
    if let Some(mut candidate) = proposal.selected.clone() {
        if explicit_profile.is_some_and(|profile| {
            route::canonical_profile_name(profile.as_str())
                != route::canonical_profile_name(candidate.profile.as_str())
        }) {
            return GateOneRouteResolution::Refused(refusal(
                deterministic,
                RouteRefusalReason::Contradiction,
                retried,
            ));
        }
        candidate.family = super::family_catalog::TaskFamilyId::Unknown;
        if !candidate
            .bases
            .iter()
            .any(|basis| basis.rule == "gui.family.unmeasured")
        {
            candidate.bases.push(RouteBasis {
                rule: "gui.family.unmeasured",
                observation: unmeasured_route::UNMEASURED_LABEL.to_string(),
            });
        }
        return GateOneRouteResolution::Selected {
            candidate,
            unmeasured: true,
            classifier_length_retry: retried,
        };
    }
    if route::profile_evidence_profiles(&deterministic.observations).len() > 1 {
        return GateOneRouteResolution::Refused(refusal(
            deterministic,
            RouteRefusalReason::Contradiction,
            retried,
        ));
    }
    let mapped = refusal_reason_from_parse_reason(base_reason);
    if mapped.is_empty_answer() {
        return empty_answer_resolution(deterministic, explicit_profile, retried);
    }
    if proposal.selected.is_none()
        && generic_route::proposal_allows_fallback(proposal)
        && !explicit_profile.is_some_and(|profile| profile != &ProfileId::Generic)
    {
        return GateOneRouteResolution::GenericFallback {
            empty_model: false,
            classifier_length_retry: retried,
        };
    }
    GateOneRouteResolution::Refused(refusal(deterministic, mapped, retried))
}

fn empty_answer_resolution(
    deterministic: &DeterministicRouteResult,
    explicit_profile: Option<&ProfileId>,
    retried: bool,
) -> GateOneRouteResolution {
    if deterministic.resolution == DeterministicResolution::ContradictoryExplicitBinding {
        return GateOneRouteResolution::Refused(refusal(
            deterministic,
            RouteRefusalReason::Contradiction,
            retried,
        ));
    }
    let profiles = route::profile_evidence_profiles(&deterministic.observations);
    if profiles.len() > 1 {
        return GateOneRouteResolution::Refused(refusal(
            deterministic,
            RouteRefusalReason::Contradiction,
            retried,
        ));
    }
    let Some(intent) = route::settled_intent(&deterministic.observations) else {
        return GateOneRouteResolution::Refused(refusal(
            deterministic,
            RouteRefusalReason::Empty,
            retried,
        ));
    };
    if profiles.len() == 1 {
        let profile_name = profiles.iter().next().expect("one profile").clone();
        let profile = ProfileId::parse(&profile_name);
        if let Some(candidate) = selected_unmeasured(deterministic, profile, intent) {
            return GateOneRouteResolution::Selected {
                candidate,
                unmeasured: true,
                classifier_length_retry: retried,
            };
        }
        if explicit_profile.is_some_and(|profile| profile != &ProfileId::Generic) {
            return GateOneRouteResolution::Refused(refusal(
                deterministic,
                RouteRefusalReason::UnsupportedPair,
                retried,
            ));
        }
    }
    if explicit_profile.is_some_and(|profile| profile != &ProfileId::Generic) {
        return GateOneRouteResolution::Refused(refusal(
            deterministic,
            RouteRefusalReason::Empty,
            retried,
        ));
    }
    GateOneRouteResolution::GenericFallback {
        empty_model: true,
        classifier_length_retry: retried,
    }
}

/// One shared entry. `classifier: None` is the GUI path: only deterministic unique and the
/// GUI's unmeasured candidate_for run, with no model and no generic fallback.
pub fn resolve_gate_one_route(
    deterministic: &DeterministicRouteResult,
    explicit_profile: Option<&ProfileId>,
    classifier: Option<&RouteProposal>,
    surface: GateOneSurface,
) -> GateOneRouteResolution {
    if let Some(proposal) = classifier {
        if surface == GateOneSurface::Gui {
            return resolver_without_model(deterministic, explicit_profile, surface);
        }
        return match resolver_with_model(deterministic, explicit_profile, proposal) {
            GateOneRouteResolution::NeedsClassifier => GateOneRouteResolution::NeedsClassifier,
            other => other,
        };
    }
    resolver_without_model(deterministic, explicit_profile, surface)
}

/// Whether the deterministic observations leave profile intent sufficiently settled for generic
/// guidance. Re-exported for the REPL note builder.
pub fn settled_intent_for_note(deterministic: &DeterministicRouteResult) -> Option<IntentId> {
    route::settled_intent(&deterministic.observations)
}

pub fn candidate_choices(deterministic: &DeterministicRouteResult) -> Vec<String> {
    if deterministic.candidates.is_empty() {
        supported_choices()
    } else {
        deterministic.candidates.iter().map(candidate_key).collect()
    }
}

pub fn fixed_reason_from_parse_reason(parse_reason: &str) -> RouteRefusalReason {
    refusal_reason_from_parse_reason(ambiguity::strip_length_retry_flag(parse_reason).0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::planner::adjudication::contract::IntentId;
    use crate::planner::profile::ProfileId;
    use crate::tui::boundary_shell::ambiguity::{
        ClassifierProvenance, ProposalStatus, RouteProposal,
    };
    use crate::tui::boundary_shell::route::{
        ExplicitRouteBinding, RouteRequest, deterministic_route,
    };

    fn deterministic(
        request: &str,
        profile: Option<&str>,
        intent: Option<IntentId>,
    ) -> DeterministicRouteResult {
        let workspace = tempfile::tempdir().unwrap();
        deterministic_route(RouteRequest {
            request,
            workspace: workspace.path(),
            explicit: ExplicitRouteBinding {
                profile: profile.map(ProfileId::parse),
                intent,
                family: None,
            },
        })
    }

    fn proposal(selected: Option<RouteCandidate>, parse_reason: &str) -> RouteProposal {
        RouteProposal {
            selected,
            alternatives: Vec::new(),
            classifier: ClassifierProvenance {
                used: true,
                provider: "stub".to_string(),
                model: "stub-model".to_string(),
                prompt_version: "fixture",
                candidate_keys: Vec::new(),
                raw_response_hash: None,
                parse_reason: parse_reason.to_string(),
            },
            status: ProposalStatus::AwaitingConfirmation,
            confirmation_required: true,
        }
    }

    #[test]
    fn profile_and_intent_without_family_are_unmeasured_and_explicit_profile_stays() {
        let result = deterministic(
            "Create a household budget app",
            Some("nextjs"),
            Some(IntentId::Create),
        );
        let resolved = resolve_gate_one_route(
            &result,
            Some(&ProfileId::Nextjs),
            None,
            GateOneSurface::Repl,
        );
        let GateOneRouteResolution::Selected {
            candidate,
            unmeasured,
            ..
        } = resolved
        else {
            panic!("expected selected");
        };
        assert!(unmeasured);
        assert_eq!(candidate.profile, ProfileId::Nextjs);
        assert_eq!(
            candidate.family,
            super::super::family_catalog::TaskFamilyId::Unknown
        );
    }

    #[test]
    fn profile_evidence_guard_keeps_intent_only_requests_out_of_unmeasured() {
        let result = deterministic("Fix the panic in src/main.rs", None, None);
        let resolved = resolve_gate_one_route(&result, None, None, GateOneSurface::Repl);
        assert!(matches!(resolved, GateOneRouteResolution::NeedsClassifier));
    }

    #[test]
    fn foreign_family_and_two_same_pair_families_are_unmeasured_in_repl_only() {
        for request in [
            "Create a Next.js todo app with a summary",
            "Create a Next.js quiz and breakout app",
        ] {
            let result = deterministic(request, Some("nextjs"), Some(IntentId::Create));
            let repl = resolve_gate_one_route(
                &result,
                Some(&ProfileId::Nextjs),
                None,
                GateOneSurface::Repl,
            );
            assert!(
                matches!(
                    repl,
                    GateOneRouteResolution::Selected {
                        unmeasured: true,
                        ..
                    }
                ),
                "{request}: {repl:?}"
            );
            let gui = resolve_gate_one_route(
                &result,
                Some(&ProfileId::Nextjs),
                None,
                GateOneSurface::Gui,
            );
            assert!(
                matches!(gui, GateOneRouteResolution::Refused(_)),
                "{request}"
            );
        }
    }

    #[test]
    fn unsupported_pair_refuses_only_with_explicit_profile() {
        let explicit = deterministic("Fix the panic", Some("python-cli"), Some(IntentId::Fix));
        let refused = resolve_gate_one_route(
            &explicit,
            Some(&ProfileId::PythonCli),
            None,
            GateOneSurface::Repl,
        );
        assert!(matches!(
            refused,
            GateOneRouteResolution::Refused(RouteRefusal {
                reason: RouteRefusalReason::UnsupportedPair,
                ..
            })
        ));

        let inferred = deterministic("Fix the CLI", None, None);
        let resolved = resolve_gate_one_route(&inferred, None, None, GateOneSurface::Repl);
        assert!(
            matches!(resolved, GateOneRouteResolution::GenericFallback { .. }),
            "{resolved:?}"
        );
    }

    #[test]
    fn model_profile_intent_is_accepted_with_family_unknown_and_outside_is_refused() {
        let result = deterministic("Build a web app", Some("nextjs"), Some(IntentId::Create));
        let mut candidate = result.candidates[0].clone();
        candidate.family = super::super::family_catalog::TaskFamilyId::Table;
        let accepted = resolve_gate_one_route(
            &result,
            Some(&ProfileId::Nextjs),
            Some(&proposal(Some(candidate), "closed_candidate_match")),
            GateOneSurface::Repl,
        );
        let GateOneRouteResolution::Selected {
            candidate,
            unmeasured: true,
            ..
        } = accepted
        else {
            panic!("expected unmeasured selected");
        };
        assert_eq!(
            candidate.family,
            super::super::family_catalog::TaskFamilyId::Unknown
        );

        let refused = resolve_gate_one_route(
            &result,
            Some(&ProfileId::Nextjs),
            Some(&proposal(None, "typed_unknown:unregistered_candidate")),
            GateOneSurface::Repl,
        );
        assert!(matches!(
            refused,
            GateOneRouteResolution::Refused(RouteRefusal {
                reason: RouteRefusalReason::OutsideList,
                ..
            })
        ));
    }

    #[test]
    fn empty_model_falls_back_when_intent_is_settled_and_refuses_when_unsettled() {
        let settled = deterministic("Create a toy", None, Some(IntentId::Create));
        let generic = resolve_gate_one_route(
            &settled,
            None,
            Some(&proposal(None, "typed_unknown:empty_output")),
            GateOneSurface::Repl,
        );
        assert!(
            matches!(
                generic,
                GateOneRouteResolution::GenericFallback {
                    empty_model: true,
                    ..
                }
            ),
            "{generic:?}"
        );

        let with_profile = deterministic("Create a toy", Some("nextjs"), Some(IntentId::Create));
        let unmeasured = resolve_gate_one_route(
            &with_profile,
            Some(&ProfileId::Nextjs),
            Some(&proposal(None, "length_retry:typed_unknown:empty_length")),
            GateOneSurface::Repl,
        );
        assert!(
            matches!(
                unmeasured,
                GateOneRouteResolution::Selected {
                    unmeasured: true,
                    classifier_length_retry: true,
                    ..
                }
            ),
            "{unmeasured:?}"
        );

        let unsettled = deterministic("Tidy up", None, None);
        let refused = resolve_gate_one_route(
            &unsettled,
            None,
            Some(&proposal(None, "typed_unknown:empty_output")),
            GateOneSurface::Repl,
        );
        assert!(
            matches!(
                refused,
                GateOneRouteResolution::Refused(RouteRefusal {
                    reason: RouteRefusalReason::Empty,
                    ..
                })
            ),
            "{refused:?}"
        );
    }

    #[test]
    fn gui_none_runs_only_steps_one_and_two() {
        let result = deterministic(
            "Create a toy with unknown things",
            Some("nextjs"),
            Some(IntentId::Create),
        );
        let gui = resolve_gate_one_route(
            &result,
            Some(&ProfileId::Nextjs),
            Some(&proposal(None, "typed_unknown:empty_output")),
            GateOneSurface::Gui,
        );
        assert!(
            matches!(
                gui,
                GateOneRouteResolution::Selected {
                    unmeasured: true,
                    ..
                }
            ),
            "{gui:?}"
        );
    }

    #[test]
    fn contradiction_shows_rule_table_words_read() {
        let result = deterministic("Create a CLI", Some("nextjs"), Some(IntentId::Create));
        assert_eq!(
            result.resolution,
            DeterministicResolution::ContradictoryExplicitBinding
        );
        let resolved = resolve_gate_one_route(
            &result,
            Some(&ProfileId::Nextjs),
            None,
            GateOneSurface::Repl,
        );
        let GateOneRouteResolution::Refused(refusal) = resolved else {
            panic!("expected contradiction refusal");
        };
        assert_eq!(refusal.reason, RouteRefusalReason::Contradiction);
        assert!(
            refusal
                .words_read
                .iter()
                .any(|word| word.word == "cli" && word.as_binding == "profile:python-cli"),
            "{:?}",
            refusal.words_read
        );
        let screen = super::super::route_refusal::render_route_refusal(
            &refusal,
            crate::tui::boundary_shell::locale::GateOneLocale::En,
            None,
        );
        assert!(screen.contains("\"cli\" as profile:python-cli"), "{screen}");
        assert!(!screen.contains("Create a CLI"), "{screen}");
    }

    #[test]
    fn provider_error_never_leaks_request_or_secret_into_screen_or_event() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        const CANARY: &str = "SYNTHETIC_GATE_ERROR_1622";
        let request = "Create a private budget app";
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        catalog
            .register_credential("SYNTHETIC_API_KEY", CANARY)
            .unwrap();
        let _scope = crate::sensitive_data::install_scope(catalog, Some(dir.path()), Some(&events));
        let result = deterministic("Create a toy", None, Some(IntentId::Create));
        let raw = format!("typed_unknown:classifier_error:provider said {request} {CANARY}");
        let resolved = resolve_gate_one_route(
            &result,
            None,
            Some(&proposal(None, &raw)),
            GateOneSurface::Repl,
        );
        let GateOneRouteResolution::Refused(refusal) = resolved else {
            panic!("expected provider error refusal");
        };
        assert_eq!(refusal.reason, RouteRefusalReason::ProviderError);
        let screen = super::super::route_refusal::render_route_refusal(
            &refusal,
            crate::tui::boundary_shell::locale::GateOneLocale::En,
            Some(&events),
        );
        assert!(!screen.contains(CANARY), "{screen}");
        assert!(!screen.contains(request), "{screen}");
        super::super::route_refusal::emit_route_refused(Some(&events), &refusal);
        let event_text = std::fs::read_to_string(&events).unwrap();
        assert!(!event_text.contains(CANARY), "{event_text}");
        assert!(!event_text.contains(request), "{event_text}");
    }

    #[test]
    fn model_chosen_profile_basis_and_guidance_are_truthful() {
        let result = deterministic("Create a helper", None, Some(IntentId::Create));
        let mut candidate = result.candidates[0].clone();
        candidate.profile = ProfileId::Ingest;
        candidate.intent = IntentId::Create;
        candidate.family = super::super::family_catalog::TaskFamilyId::Unknown;
        candidate.bases.push(RouteBasis {
            rule: "model.profile",
            observation: "ingest".to_string(),
        });
        let resolved = resolve_gate_one_route(
            &result,
            None,
            Some(&proposal(Some(candidate), "closed_candidate_match")),
            GateOneSurface::Repl,
        );
        let GateOneRouteResolution::Selected { candidate, .. } = resolved else {
            panic!("expected selected");
        };
        assert!(
            candidate
                .bases
                .iter()
                .any(|basis| basis.rule == "model.profile" && basis.observation == "ingest")
        );
    }

    #[test]
    fn two_profile_evidence_refuses_contradiction_for_every_answer_kind() {
        for request in [
            "Create a Next.js app with a CLI",
            "Fix the Next.js CLI",
            "Create a snapshot csv viewer",
        ] {
            let result = deterministic(request, None, None);
            assert_eq!(
                route::profile_evidence_profiles(&result.observations).len(),
                2,
                "{request}: {:?}",
                result.observations
            );
            for parse_reason in [
                "typed_unknown:empty_output",
                ambiguity::PARSE_REASON_CLASSIFIER_NO_CANDIDATE,
                "typed_unknown:invalid_output:malformed json",
            ] {
                let resolved = resolve_gate_one_route(
                    &result,
                    None,
                    Some(&proposal(None, parse_reason)),
                    GateOneSurface::Repl,
                );
                let GateOneRouteResolution::Refused(refusal) = resolved else {
                    panic!(
                        "{request} / {parse_reason}: expected contradiction refusal, got {resolved:?}"
                    );
                };
                assert_eq!(
                    refusal.reason,
                    RouteRefusalReason::Contradiction,
                    "{request} / {parse_reason}"
                );
                assert!(
                    !refusal.words_read.is_empty(),
                    "{request} / {parse_reason}: words read"
                );
                let screen = super::super::route_refusal::render_route_refusal(
                    &refusal,
                    crate::tui::boundary_shell::locale::GateOneLocale::En,
                    None,
                );
                assert!(screen.contains("Reason:"), "{screen}");
                assert!(screen.contains("Read:"), "{screen}");
                assert!(screen.contains("Next step:"), "{screen}");
            }
            if let Some(candidate) = result.candidates.first().cloned() {
                let selected_profile = candidate.profile.clone();
                let resolved = resolve_gate_one_route(
                    &result,
                    None,
                    Some(&proposal(Some(candidate), "closed_candidate_match")),
                    GateOneSurface::Repl,
                );
                assert!(
                    matches!(
                        resolved,
                        GateOneRouteResolution::Selected {
                            ref candidate,
                            unmeasured: true,
                            ..
                        } if candidate.profile == selected_profile
                    ),
                    "{request}: {resolved:?}"
                );
            }
        }
    }

    fn deterministic_in_workspace(
        workspace: &std::path::Path,
        request: &str,
        profile: Option<&str>,
        intent: Option<IntentId>,
    ) -> DeterministicRouteResult {
        deterministic_route(RouteRequest {
            request,
            workspace,
            explicit: ExplicitRouteBinding {
                profile: profile.map(ProfileId::parse),
                intent,
                family: None,
            },
        })
    }

    #[test]
    fn two_profile_evidence_selected_candidate_reaches_the_selected_profiles_card() {
        let nextjs_workspace = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(nextjs_workspace.path().join("app")).unwrap();
        std::fs::write(nextjs_workspace.path().join("package.json"), "{}").unwrap();
        std::fs::write(
            nextjs_workspace.path().join("app/page.tsx"),
            "export default function Page() { return null; }\n",
        )
        .unwrap();
        let empty_workspace = tempfile::tempdir().unwrap();
        for (workspace, request, intent, selected_profile) in [
            (
                nextjs_workspace.path(),
                "Create a csv export button",
                IntentId::Create,
                "nextjs",
            ),
            (
                nextjs_workspace.path(),
                "Fix the csv export",
                IntentId::Fix,
                "nextjs",
            ),
            (
                nextjs_workspace.path(),
                "Fix the cli flag",
                IntentId::Fix,
                "nextjs",
            ),
            (
                empty_workspace.path(),
                "Create a CLI that converts csv to json",
                IntentId::Create,
                "python-cli",
            ),
            (
                empty_workspace.path(),
                "CSVを集計するコマンドラインツールを作って",
                IntentId::Create,
                "python-cli",
            ),
            (
                empty_workspace.path(),
                "Create a Next.js app that shows a csv file",
                IntentId::Create,
                "nextjs",
            ),
        ] {
            let result = deterministic_in_workspace(workspace, request, None, None);
            let profiles = route::profile_evidence_profiles(&result.observations);
            assert!(
                profiles.len() >= 2,
                "{request}: expected at least two profiles, got {profiles:?}"
            );
            let profile = ProfileId::parse(selected_profile);
            let candidate = result
                .candidates
                .iter()
                .find(|candidate| candidate.profile == profile && candidate.intent == intent)
                .cloned()
                .unwrap_or_else(|| {
                    panic!(
                        "{request}: no candidate for {selected_profile} / {intent:?} in {:?}",
                        result.candidates
                    )
                });
            let resolved = resolve_gate_one_route(
                &result,
                None,
                Some(&proposal(Some(candidate), "closed_candidate_match")),
                GateOneSurface::Repl,
            );
            assert!(
                matches!(
                    resolved,
                    GateOneRouteResolution::Selected {
                        ref candidate,
                        unmeasured: true,
                        ..
                    } if candidate.profile == profile
                        && candidate.family
                            == super::super::family_catalog::TaskFamilyId::Unknown
                ),
                "{request}: expected the {selected_profile} card, got {resolved:?}"
            );
        }
    }

    #[test]
    fn explicit_profile_contradiction_refuses_whatever_the_model_answers() {
        let conflict = deterministic("Create a CLI", Some("nextjs"), Some(IntentId::Create));
        assert_eq!(
            conflict.resolution,
            DeterministicResolution::ContradictoryExplicitBinding
        );
        let other = deterministic("Create a toy", Some("nextjs"), Some(IntentId::Create));
        let selected = other.candidates.first().cloned().unwrap();
        for classifier in [
            None,
            Some(proposal(None, "typed_unknown:empty_output")),
            Some(proposal(Some(selected), "closed_candidate_match")),
        ] {
            let resolved = resolve_gate_one_route(
                &conflict,
                Some(&ProfileId::Nextjs),
                classifier.as_ref(),
                GateOneSurface::Repl,
            );
            let GateOneRouteResolution::Refused(refusal) = resolved else {
                panic!("explicit contradiction must refuse: {resolved:?}");
            };
            assert_eq!(refusal.reason, RouteRefusalReason::Contradiction);
            assert!(
                refusal
                    .words_read
                    .iter()
                    .any(|word| word.word == "cli" && word.as_binding == "profile:python-cli"),
                "{:?}",
                refusal.words_read
            );
        }
    }

    #[test]
    fn two_profile_contradiction_names_profile_examples_for_supported_pairs() {
        use crate::tui::boundary_shell::locale::GateOneLocale;
        let dir = tempfile::tempdir().unwrap();
        for (request, expected, absent) in [
            (
                "Create a Next.js app with a CLI",
                vec![
                    "--profile nextjs",
                    "--profile python-cli",
                    "/profile nextjs",
                    "/profile python-cli",
                    "nextjs × create",
                    "python-cli × create",
                ],
                Vec::<&str>::new(),
            ),
            (
                "Fix the Next.js CLI",
                vec!["--profile nextjs", "/profile nextjs", "nextjs × fix"],
                vec!["--profile python-cli", "/profile python-cli"],
            ),
            (
                "Create a snapshot csv viewer",
                vec![
                    "--profile data",
                    "--profile ingest",
                    "/profile data",
                    "/profile ingest",
                    "data × create",
                    "ingest × create",
                ],
                Vec::<&str>::new(),
            ),
        ] {
            let result = deterministic_in_workspace(dir.path(), request, None, None);
            let resolved = resolve_gate_one_route(
                &result,
                None,
                Some(&proposal(None, "typed_unknown:empty_output")),
                GateOneSurface::Repl,
            );
            let GateOneRouteResolution::Refused(refusal) = resolved else {
                panic!("{request}: expected contradiction refusal, got {resolved:?}");
            };
            assert_eq!(refusal.reason, RouteRefusalReason::Contradiction);
            for locale in [GateOneLocale::En, GateOneLocale::Ja] {
                let screen =
                    super::super::route_refusal::render_route_refusal(&refusal, locale, None);
                for marker in &expected {
                    assert!(screen.contains(marker), "{request} {locale:?}: {screen}");
                }
                for marker in &absent {
                    assert!(!screen.contains(marker), "{request} {locale:?}: {screen}");
                }
                let read_label = match locale {
                    GateOneLocale::En => "Read:",
                    GateOneLocale::Ja => "読み取り:",
                };
                assert!(
                    screen.contains(read_label),
                    "{request} {locale:?}: {screen}"
                );
                if locale == GateOneLocale::Ja {
                    assert!(!screen.contains("いずれか"), "{request}: {screen}");
                }
            }
        }
    }

    #[test]
    fn explicit_profile_among_two_profile_evidences_resolves_to_that_profile() {
        let nextjs_workspace = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(nextjs_workspace.path().join("app")).unwrap();
        std::fs::write(nextjs_workspace.path().join("package.json"), "{}").unwrap();
        std::fs::write(
            nextjs_workspace.path().join("app/page.tsx"),
            "export default function Page() { return null; }\n",
        )
        .unwrap();
        let empty_workspace = tempfile::tempdir().unwrap();
        for (workspace, request, explicit, expected_profile) in [
            (
                nextjs_workspace.path(),
                "Create a csv export button",
                "nextjs",
                "nextjs",
            ),
            (
                nextjs_workspace.path(),
                "Fix the csv export",
                "nextjs",
                "nextjs",
            ),
            (
                nextjs_workspace.path(),
                "Fix the cli flag",
                "nextjs",
                "nextjs",
            ),
            (
                empty_workspace.path(),
                "Create a CLI that converts csv to json",
                "python-cli",
                "python-cli",
            ),
            (
                empty_workspace.path(),
                "CSVを集計するコマンドラインツールを作って",
                "python-cli",
                "python-cli",
            ),
            (
                empty_workspace.path(),
                "Create a Next.js app that shows a csv file",
                "nextjs",
                "nextjs",
            ),
            (
                empty_workspace.path(),
                "Create a Next.js app with a CLI",
                "nextjs",
                "nextjs",
            ),
            (
                empty_workspace.path(),
                "Create a Next.js app with a CLI",
                "python-cli",
                "python-cli",
            ),
            (
                empty_workspace.path(),
                "Fix the Next.js CLI",
                "nextjs",
                "nextjs",
            ),
        ] {
            let result = deterministic_in_workspace(workspace, request, Some(explicit), None);
            assert_ne!(
                result.resolution,
                DeterministicResolution::ContradictoryExplicitBinding,
                "{request} / --profile {explicit}: {:?}",
                result.observations
            );
            let profile = ProfileId::parse(explicit);
            assert!(
                result
                    .candidates
                    .iter()
                    .all(|candidate| candidate.profile == profile),
                "{request} / --profile {explicit}: {:?}",
                result.candidates
            );
            let resolved =
                resolve_gate_one_route(&result, Some(&profile), None, GateOneSurface::Repl);
            let GateOneRouteResolution::Selected {
                candidate,
                unmeasured: true,
                ..
            } = resolved
            else {
                panic!("{request} / --profile {explicit}: {resolved:?}");
            };
            assert_eq!(candidate.profile, ProfileId::parse(expected_profile));
            assert_eq!(
                candidate.family,
                super::super::family_catalog::TaskFamilyId::Unknown
            );
        }
    }

    #[test]
    fn explicit_profile_not_matching_the_candidates_still_contradicts() {
        let dir = tempfile::tempdir().unwrap();
        for (request, explicit) in [
            ("Create a CLI", "nextjs"),
            ("Create a Next.js app with a CLI", "data"),
            ("Fix the Next.js CLI", "data"),
            ("Create a snapshot csv viewer", "nextjs"),
        ] {
            let result = deterministic_in_workspace(dir.path(), request, Some(explicit), None);
            assert_eq!(
                result.resolution,
                DeterministicResolution::ContradictoryExplicitBinding,
                "{request} / --profile {explicit}: {:?}",
                result.observations
            );
            let resolved = resolve_gate_one_route(
                &result,
                Some(&ProfileId::parse(explicit)),
                None,
                GateOneSurface::Repl,
            );
            assert!(
                matches!(
                    resolved,
                    GateOneRouteResolution::Refused(RouteRefusal {
                        reason: RouteRefusalReason::Contradiction,
                        ..
                    })
                ),
                "{request} / --profile {explicit}: {resolved:?}"
            );
        }
    }

    #[test]
    fn explicit_unsupported_pair_among_two_evidences_refuses_unsupported_pair() {
        let dir = tempfile::tempdir().unwrap();
        let result =
            deterministic_in_workspace(dir.path(), "Fix the Next.js CLI", Some("python-cli"), None);
        assert_ne!(
            result.resolution,
            DeterministicResolution::ContradictoryExplicitBinding,
            "{:?}",
            result.observations
        );
        let resolved = resolve_gate_one_route(
            &result,
            Some(&ProfileId::PythonCli),
            None,
            GateOneSurface::Repl,
        );
        assert!(
            matches!(
                resolved,
                GateOneRouteResolution::Refused(RouteRefusal {
                    reason: RouteRefusalReason::UnsupportedPair,
                    ..
                })
            ),
            "{resolved:?}"
        );
    }

    #[test]
    fn explicit_profile_contradicting_the_workspace_still_refuses() {
        let nextjs_workspace = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(nextjs_workspace.path().join("app")).unwrap();
        std::fs::write(nextjs_workspace.path().join("package.json"), "{}").unwrap();
        std::fs::write(
            nextjs_workspace.path().join("app/page.tsx"),
            "export default function Page() { return null; }\n",
        )
        .unwrap();
        for (request, explicit) in [
            ("Create a CLI tool", "python-cli"),
            ("Create a csv export button", "data"),
            ("Fix the cli flag", "python-cli"),
            ("Create a csv export button", "ingest"),
        ] {
            let result =
                deterministic_in_workspace(nextjs_workspace.path(), request, Some(explicit), None);
            assert_eq!(
                result.resolution,
                DeterministicResolution::ContradictoryExplicitBinding,
                "{request} / --profile {explicit}: {:?}",
                result.observations
            );
            let resolved = resolve_gate_one_route(
                &result,
                Some(&ProfileId::parse(explicit)),
                None,
                GateOneSurface::Repl,
            );
            assert!(
                matches!(
                    resolved,
                    GateOneRouteResolution::Refused(RouteRefusal {
                        reason: RouteRefusalReason::Contradiction,
                        ..
                    })
                ),
                "{request} / --profile {explicit}: {resolved:?}"
            );
        }
    }

    #[test]
    fn model_selected_workspace_contradicting_candidate_still_reaches_a_card() {
        let nextjs_workspace = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(nextjs_workspace.path().join("app")).unwrap();
        std::fs::write(nextjs_workspace.path().join("package.json"), "{}").unwrap();
        std::fs::write(
            nextjs_workspace.path().join("app/page.tsx"),
            "export default function Page() { return null; }\n",
        )
        .unwrap();
        let result = deterministic_in_workspace(
            nextjs_workspace.path(),
            "Create a csv export button",
            None,
            None,
        );
        let candidate = result
            .candidates
            .iter()
            .find(|candidate| {
                candidate.profile == ProfileId::Data && candidate.intent == IntentId::Create
            })
            .cloned()
            .expect("data candidate contradicts the nextjs workspace");
        let resolved = resolve_gate_one_route(
            &result,
            None,
            Some(&proposal(Some(candidate), "closed_candidate_match")),
            GateOneSurface::Repl,
        );
        let GateOneRouteResolution::Selected {
            candidate,
            unmeasured: true,
            ..
        } = resolved
        else {
            panic!(
                "model-selected workspace-contradicting candidate must reach a card: {resolved:?}"
            );
        };
        assert_eq!(candidate.profile, ProfileId::Data);
    }

    #[test]
    fn classifier_timeout_parse_reason_maps_to_timeout_refusal() {
        for raw in [
            "typed_unknown:classifier_error:phase_step_planner_timeout: provider call exceeded configured deadline of 30s",
            "typed_unknown:classifier_error:operation timed out",
        ] {
            assert_eq!(
                fixed_reason_from_parse_reason(raw),
                RouteRefusalReason::ProviderTimeout,
                "{raw}"
            );
        }
        assert_eq!(
            fixed_reason_from_parse_reason(
                "typed_unknown:classifier_error:provider said empty_length empty_output"
            ),
            RouteRefusalReason::ProviderError
        );
    }

    #[test]
    fn parse_reason_labels_use_prefix_not_substrings() {
        assert_eq!(
            fixed_reason_from_parse_reason(
                "typed_unknown:invalid_output:unknown field `empty_output`"
            ),
            RouteRefusalReason::InvalidShape
        );
        assert_eq!(
            fixed_reason_from_parse_reason(
                "typed_unknown:classifier_error:provider said empty_length empty_output"
            ),
            RouteRefusalReason::ProviderError
        );
        assert_eq!(
            fixed_reason_from_parse_reason(
                "typed_unknown:classifier_error:provider_response_limit: response was too large"
            ),
            RouteRefusalReason::ResponseLimit
        );

        let result = deterministic("Create a toy", None, Some(IntentId::Create));
        let malformed = resolve_gate_one_route(
            &result,
            None,
            Some(&proposal(
                None,
                "typed_unknown:invalid_output:unknown field `empty_output`",
            )),
            GateOneSurface::Repl,
        );
        assert!(
            matches!(
                malformed,
                GateOneRouteResolution::Refused(RouteRefusal {
                    reason: RouteRefusalReason::InvalidShape,
                    ..
                })
            ),
            "{malformed:?}"
        );
        let provider_error = resolve_gate_one_route(
            &result,
            None,
            Some(&proposal(
                None,
                "typed_unknown:classifier_error:provider said empty_length empty_output",
            )),
            GateOneSurface::Repl,
        );
        assert!(
            matches!(
                provider_error,
                GateOneRouteResolution::Refused(RouteRefusal {
                    reason: RouteRefusalReason::ProviderError,
                    ..
                })
            ),
            "{provider_error:?}"
        );
    }
}
