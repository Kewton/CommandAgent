use crate::planner::adjudication::contract::IntentId;
use crate::planner::profile_descriptor::{
    DATA_PROFILE_ID, INGEST_PROFILE_ID, NEXTJS_PROFILE_ID, PYTHON_CLI_PROFILE_ID,
    descriptor_for_name,
};

use super::band_catalog::{
    BandValue, CLI_MEANING, DATA_MEANING, FIX_MEANING, INGEST_MEANING, INVESTIGATION_MEANING,
    NEXTJS_MEANING,
};
use super::confirmation::ConfirmationIdentity;
use super::family_catalog::TaskFamilyId;
use super::route::{DeterministicResolution, DeterministicRouteResult, RouteBasis, RouteCandidate};

pub const UNMEASURED_LABEL: &str = "未計測";

pub const UNMEASURED_PAIRS: &[(&str, IntentId)] = &[
    (NEXTJS_PROFILE_ID, IntentId::Create),
    (NEXTJS_PROFILE_ID, IntentId::Fix),
    (DATA_PROFILE_ID, IntentId::Create),
    (DATA_PROFILE_ID, IntentId::Investigate),
    (PYTHON_CLI_PROFILE_ID, IntentId::Create),
    (INGEST_PROFILE_ID, IntentId::Create),
];

const fn unmeasured_band(
    profile: &'static str,
    intent: IntentId,
    full_meaning: &'static str,
) -> BandValue {
    BandValue {
        profile,
        intent,
        family: TaskFamilyId::Unknown,
        full: 0,
        denominator: 0,
        display_rate: UNMEASURED_LABEL,
        arm: UNMEASURED_LABEL,
        measurement: UNMEASURED_LABEL,
        source: UNMEASURED_LABEL,
        full_meaning,
    }
}

static NEXTJS_CREATE_UNMEASURED_BAND: BandValue =
    unmeasured_band(NEXTJS_PROFILE_ID, IntentId::Create, NEXTJS_MEANING);
static NEXTJS_FIX_UNMEASURED_BAND: BandValue =
    unmeasured_band(NEXTJS_PROFILE_ID, IntentId::Fix, FIX_MEANING);
static DATA_CREATE_UNMEASURED_BAND: BandValue =
    unmeasured_band(DATA_PROFILE_ID, IntentId::Create, DATA_MEANING);
static DATA_INVESTIGATE_UNMEASURED_BAND: BandValue = unmeasured_band(
    DATA_PROFILE_ID,
    IntentId::Investigate,
    INVESTIGATION_MEANING,
);
static PYTHON_CLI_CREATE_UNMEASURED_BAND: BandValue =
    unmeasured_band(PYTHON_CLI_PROFILE_ID, IntentId::Create, CLI_MEANING);
static INGEST_CREATE_UNMEASURED_BAND: BandValue =
    unmeasured_band(INGEST_PROFILE_ID, IntentId::Create, INGEST_MEANING);

fn canonical_profile(profile: &str) -> Option<&'static str> {
    descriptor_for_name(profile).map(|descriptor| descriptor.canonical)
}

pub fn supported_intents_for(profile: &str) -> Vec<&'static str> {
    let Some(canonical) = canonical_profile(profile) else {
        return Vec::new();
    };
    UNMEASURED_PAIRS
        .iter()
        .filter(|(candidate, _)| *candidate == canonical)
        .map(|(_, intent)| intent.as_str())
        .collect()
}

pub fn is_supported_unmeasured_pair(profile: &str, intent: IntentId) -> bool {
    supported_intents_for(profile)
        .into_iter()
        .any(|supported| supported == intent.as_str())
}

pub fn supported_pairs_description() -> String {
    UNMEASURED_PAIRS
        .iter()
        .map(|(profile, intent)| format!("{profile} × {}", intent.as_str()))
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn candidate_for(result: &DeterministicRouteResult) -> Option<RouteCandidate> {
    if result.resolution != DeterministicResolution::Ambiguous
        || result.candidates.is_empty()
        || result.observations.iter().any(is_family_observation)
        || !result.observations.iter().any(is_intent_observation)
    {
        return None;
    }
    let first = result.candidates.first()?;
    let canonical = canonical_profile(first.profile.as_str())?;
    let intent = first.intent;
    let same_pair = result.candidates.iter().all(|candidate| {
        candidate.intent == intent
            && canonical_profile(candidate.profile.as_str()) == Some(canonical)
    });
    if !same_pair || !UNMEASURED_PAIRS.contains(&(canonical, intent)) {
        return None;
    }
    Some(unmeasured_candidate(
        first.profile.clone(),
        intent,
        &result.observations,
    ))
}

/// Build the unmeasured candidate for a settled supported profile×intent pair.
pub fn candidate_for_pair(
    profile: &crate::planner::profile::ProfileId,
    intent: IntentId,
    observations: &[RouteBasis],
) -> Option<RouteCandidate> {
    let canonical = canonical_profile(profile.as_str())?;
    if !UNMEASURED_PAIRS.contains(&(canonical, intent)) {
        return None;
    }
    Some(unmeasured_candidate(profile.clone(), intent, observations))
}

fn unmeasured_candidate(
    profile: crate::planner::profile::ProfileId,
    intent: IntentId,
    observations: &[RouteBasis],
) -> RouteCandidate {
    let contract_ref = super::route::contract_ref(
        canonical_profile(profile.as_str()).unwrap_or(profile.as_str()),
        intent,
    );
    RouteCandidate {
        profile,
        intent,
        family: TaskFamilyId::Unknown,
        bases: observations
            .iter()
            .cloned()
            .chain(std::iter::once(RouteBasis {
                rule: "gui.family.unmeasured",
                observation: UNMEASURED_LABEL.to_string(),
            }))
            .collect(),
        contract_ref,
    }
}

pub fn band_for(candidate: &RouteCandidate) -> Option<&'static BandValue> {
    unmeasured_band_for(candidate).or_else(|| super::generic_route::band_for(candidate))
}

fn unmeasured_band_for(candidate: &RouteCandidate) -> Option<&'static BandValue> {
    if candidate.family != TaskFamilyId::Unknown {
        return None;
    }
    let canonical = canonical_profile(candidate.profile.as_str())?;
    match (canonical, candidate.intent) {
        (NEXTJS_PROFILE_ID, IntentId::Create) => Some(&NEXTJS_CREATE_UNMEASURED_BAND),
        (NEXTJS_PROFILE_ID, IntentId::Fix) => Some(&NEXTJS_FIX_UNMEASURED_BAND),
        (DATA_PROFILE_ID, IntentId::Create) => Some(&DATA_CREATE_UNMEASURED_BAND),
        (DATA_PROFILE_ID, IntentId::Investigate) => Some(&DATA_INVESTIGATE_UNMEASURED_BAND),
        (PYTHON_CLI_PROFILE_ID, IntentId::Create) => Some(&PYTHON_CLI_CREATE_UNMEASURED_BAND),
        (INGEST_PROFILE_ID, IntentId::Create) => Some(&INGEST_CREATE_UNMEASURED_BAND),
        _ => None,
    }
}

pub fn is_unmeasured_identity(identity: &ConfirmationIdentity) -> bool {
    registered_unmeasured_identity(identity) || is_generic_unmeasured_identity(identity)
}

fn registered_unmeasured_identity(identity: &ConfirmationIdentity) -> bool {
    let Some(descriptor) = descriptor_for_name(&identity.profile) else {
        return false;
    };
    let Some(intent) = intent_from_str(&identity.intent) else {
        return false;
    };
    identity.draft_manifest.is_none()
        && identity.task_family == TaskFamilyId::Unknown.as_str()
        && identity.band_full == 0
        && identity.band_denominator == 0
        && [
            identity.band_rate.as_str(),
            identity.band_arm.as_str(),
            identity.band_measurement.as_str(),
            identity.band_source.as_str(),
        ]
        .into_iter()
        .all(|value| value == UNMEASURED_LABEL)
        && UNMEASURED_PAIRS.contains(&(descriptor.canonical, intent))
        && identity.contract_ref == super::route::contract_ref(descriptor.canonical, intent)
}

pub fn is_generic_unmeasured_identity(identity: &ConfirmationIdentity) -> bool {
    identity.draft_manifest.is_none()
        && super::generic_route::is_generic_profile(&identity.profile)
        && identity.contract_ref == super::generic_route::GENERIC_UNMEASURED_CONTRACT_REF
        && identity.contract_checks
            == [super::generic_route::GENERIC_EXECUTION_HONESTY_CHECK.to_string()]
        && matches!(identity.intent.as_str(), "create" | "fix" | "investigate")
        && identity.task_family == TaskFamilyId::Unknown.as_str()
        && identity.band_full == 0
        && identity.band_denominator == 0
        && [
            identity.band_rate.as_str(),
            identity.band_arm.as_str(),
            identity.band_measurement.as_str(),
            identity.band_source.as_str(),
        ]
        .into_iter()
        .all(|value| value == UNMEASURED_LABEL)
        && matches!(&identity.pack, super::confirmation::PackSelection::None)
}

fn intent_from_str(value: &str) -> Option<IntentId> {
    match value {
        "create" => Some(IntentId::Create),
        "fix" => Some(IntentId::Fix),
        "investigate" => Some(IntentId::Investigate),
        _ => None,
    }
}

fn is_intent_observation(basis: &RouteBasis) -> bool {
    basis.rule == "explicit.intent" || basis.rule.starts_with("request.intent.")
}

fn is_family_observation(basis: &RouteBasis) -> bool {
    basis.rule == "explicit.family"
        || basis.rule == "request.family"
        || basis.rule.starts_with("material.family.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::planner::profile::ProfileId;
    use crate::tui::boundary_shell::confirmation::{ExecutionPins, PackSelection};
    use crate::tui::boundary_shell::route::{
        ExplicitRouteBinding, RouteRequest, deterministic_route,
    };

    #[test]
    fn unclassified_create_request_gets_only_the_unmeasured_family() {
        let workspace = tempfile::tempdir().unwrap();
        let result = deterministic_route(RouteRequest {
            request: "Create a small team homepage",
            workspace: workspace.path(),
            explicit: ExplicitRouteBinding {
                profile: Some(ProfileId::parse(NEXTJS_PROFILE_ID)),
                intent: Some(IntentId::Create),
                family: None,
            },
        });

        assert_eq!(result.resolution, DeterministicResolution::Ambiguous);
        let selected = candidate_for(&result).unwrap();
        assert_eq!(selected.family, TaskFamilyId::Unknown);
        let band = band_for(&selected).unwrap();
        assert_eq!(band.denominator, 0);
        assert_eq!(band.display_rate, UNMEASURED_LABEL);
        assert_eq!(band.source, UNMEASURED_LABEL);
    }

    #[test]
    fn inferred_create_without_a_family_is_also_admitted() {
        let workspace = tempfile::tempdir().unwrap();
        let result = deterministic_route(RouteRequest {
            request: "Create a small team homepage",
            workspace: workspace.path(),
            explicit: ExplicitRouteBinding {
                profile: Some(ProfileId::parse(NEXTJS_PROFILE_ID)),
                ..ExplicitRouteBinding::default()
            },
        });

        assert_eq!(
            candidate_for(&result).map(|candidate| candidate.intent),
            Some(IntentId::Create)
        );
    }

    #[test]
    fn family_evidence_and_other_ambiguous_routes_are_not_promoted() {
        let workspace = tempfile::tempdir().unwrap();
        for (profile, request) in [
            (NEXTJS_PROFILE_ID, "Create a Quiz and Breakout game"),
            (NEXTJS_PROFILE_ID, "Create a schema explorer"),
            (
                PYTHON_CLI_PROFILE_ID,
                "Create a CLI with 件数・合計・平均 and --pattern",
            ),
        ] {
            let result = deterministic_route(RouteRequest {
                request,
                workspace: workspace.path(),
                explicit: ExplicitRouteBinding {
                    profile: Some(ProfileId::parse(profile)),
                    intent: Some(IntentId::Create),
                    family: None,
                },
            });
            assert!(candidate_for(&result).is_none(), "{profile}: {result:?}");
        }
    }

    #[test]
    fn supported_unmeasured_pairs_promote_with_their_route_contract_reference() {
        let workspace = tempfile::tempdir().unwrap();
        for (profile, intent, request, contract_ref) in [
            (
                NEXTJS_PROFILE_ID,
                IntentId::Create,
                "家計簿アプリを作ってください",
                "docs/nextjs-profile-contract.md",
            ),
            (
                NEXTJS_PROFILE_ID,
                IntentId::Fix,
                "ボタンの色が反映されない不具合を修正してください",
                "docs/fix-intent-contract.md",
            ),
            (
                DATA_PROFILE_ID,
                IntentId::Create,
                "CSV を読んで売上を集計してください",
                "docs/dev/data-profile-contract.md",
            ),
            (
                DATA_PROFILE_ID,
                IntentId::Investigate,
                "売上の数字が合わない原因を調査してください",
                "docs/investigation-intent-contract.md",
            ),
            (
                PYTHON_CLI_PROFILE_ID,
                IntentId::Create,
                "名前を表示する CLI",
                "docs/cli-profile-contract.md",
            ),
            (
                INGEST_PROFILE_ID,
                IntentId::Create,
                "HTML から取り込んでください",
                "docs/ingest-profile-contract.md",
            ),
        ] {
            let result = deterministic_route(RouteRequest {
                request,
                workspace: workspace.path(),
                explicit: ExplicitRouteBinding {
                    profile: Some(ProfileId::parse(profile)),
                    intent: Some(intent),
                    family: None,
                },
            });
            let selected = candidate_for(&result)
                .unwrap_or_else(|| panic!("{profile} × {:?} was not promoted: {result:?}", intent));
            assert_eq!(selected.family, TaskFamilyId::Unknown, "{profile}");
            assert_eq!(selected.contract_ref, contract_ref, "{profile}");
            let band = band_for(&selected).expect("unmeasured band");
            assert_eq!(band.profile, profile);
            assert_eq!(band.intent, intent);
            assert_eq!(band.denominator, 0);
            assert_eq!(band.display_rate, UNMEASURED_LABEL);
        }
    }

    #[test]
    fn unregistered_pairs_are_not_promoted() {
        let workspace = tempfile::tempdir().unwrap();
        for (profile, intent, request) in [
            (
                PYTHON_CLI_PROFILE_ID,
                IntentId::Fix,
                "wordcount CLI の数え方を修正してください",
            ),
            (
                DATA_PROFILE_ID,
                IntentId::Fix,
                "CSV の読み込みを修正してください",
            ),
            ("generic", IntentId::Create, "Create a helper script"),
            (
                "community-mini-app",
                IntentId::Create,
                "Create a small community app",
            ),
            (
                NEXTJS_PROFILE_ID,
                IntentId::Investigate,
                "売上の数字が合わない原因を調査してください",
            ),
            (
                INGEST_PROFILE_ID,
                IntentId::Fix,
                "スナップショットの読み込みを修正してください",
            ),
        ] {
            let result = deterministic_route(RouteRequest {
                request,
                workspace: workspace.path(),
                explicit: ExplicitRouteBinding {
                    profile: Some(ProfileId::parse(profile)),
                    intent: Some(intent),
                    family: None,
                },
            });
            assert!(
                candidate_for(&result).is_none(),
                "{profile} × {:?}: {result:?}",
                intent
            );
        }
    }

    #[test]
    fn missing_intent_observation_is_not_silently_treated_as_create() {
        let workspace = tempfile::tempdir().unwrap();
        for (profile, request) in [
            (NEXTJS_PROFILE_ID, "Polish the team homepage"),
            (PYTHON_CLI_PROFILE_ID, "Polish the CLI tool"),
        ] {
            let result = deterministic_route(RouteRequest {
                request,
                workspace: workspace.path(),
                explicit: ExplicitRouteBinding {
                    profile: Some(ProfileId::parse(profile)),
                    ..ExplicitRouteBinding::default()
                },
            });
            assert!(candidate_for(&result).is_none(), "{profile}: {result:?}");
        }
    }

    fn generic_identity(root: &std::path::Path) -> ConfirmationIdentity {
        let candidate = RouteCandidate {
            profile: ProfileId::Generic,
            intent: IntentId::Create,
            family: TaskFamilyId::Unknown,
            bases: vec![RouteBasis {
                rule: "generic.fallback",
                observation: UNMEASURED_LABEL.to_string(),
            }],
            contract_ref: super::super::generic_route::GENERIC_UNMEASURED_CONTRACT_REF,
        };
        let band = super::super::generic_route::band_for(&candidate).unwrap();
        let mut identity = ConfirmationIdentity::new(
            "create a helper".to_string(),
            root,
            &candidate,
            band,
            ExecutionPins {
                planner_provider: "ollama".to_string(),
                planner_model: "planner".to_string(),
                executor_provider: "ollama".to_string(),
                executor_model: "executor".to_string(),
                preset: "profile".to_string(),
                think: None,
                openai_compatible_base_url: None,
                openai_compatible_context_budget: None,
            },
            PackSelection::None,
        )
        .unwrap();
        identity.contract_checks =
            vec![super::super::generic_route::GENERIC_EXECUTION_HONESTY_CHECK.to_string()];
        identity
    }

    fn unmeasured_identity(
        root: &std::path::Path,
        profile: &str,
        intent: IntentId,
        family: TaskFamilyId,
        band: &BandValue,
    ) -> ConfirmationIdentity {
        let candidate = RouteCandidate {
            profile: ProfileId::parse(profile),
            intent,
            family,
            bases: vec![RouteBasis {
                rule: "fixture",
                observation: family.to_string(),
            }],
            contract_ref: super::super::route::contract_ref(profile, intent),
        };
        ConfirmationIdentity::new(
            "fixture".to_string(),
            root,
            &candidate,
            band,
            ExecutionPins {
                planner_provider: "ollama".to_string(),
                planner_model: "planner".to_string(),
                executor_provider: "ollama".to_string(),
                executor_model: "executor".to_string(),
                preset: "profile".to_string(),
                think: None,
                openai_compatible_base_url: None,
                openai_compatible_context_budget: None,
            },
            PackSelection::None,
        )
        .unwrap()
    }

    #[test]
    fn generic_unmeasured_identity_is_explicit_and_measured_profiles_are_not_weakened() {
        let workspace = tempfile::tempdir().unwrap();
        let generic = generic_identity(workspace.path());
        assert!(is_generic_unmeasured_identity(&generic));
        assert!(is_unmeasured_identity(&generic));
        assert_eq!(generic.band_denominator, 0);
        assert_eq!(generic.band_rate, UNMEASURED_LABEL);

        let mut wrong_contract = generic.clone();
        wrong_contract.contract_ref = "docs/cli-profile-contract.md".to_string();
        assert!(!is_unmeasured_identity(&wrong_contract));

        let mut wrong_checks = generic.clone();
        wrong_checks.contract_checks = vec!["create_acceptance".to_string()];
        assert!(!is_unmeasured_identity(&wrong_checks));

        let mut pinned_pack = generic.clone();
        pinned_pack.pack = PackSelection::Pinned {
            id: "cli-assist".to_string(),
            version: "1.1.0".to_string(),
            hash: "sha256:fixture".to_string(),
            point: "cli-validation".to_string(),
            source: crate::planner::pack::catalog::PackSource::Admitted,
        };
        assert!(!is_unmeasured_identity(&pinned_pack));

        let measured = ConfirmationIdentity::new(
            "create a CLI".to_string(),
            workspace.path(),
            &RouteCandidate {
                profile: ProfileId::PythonCli,
                intent: IntentId::Create,
                family: TaskFamilyId::Generic,
                bases: vec![RouteBasis {
                    rule: "fixture",
                    observation: "stats".to_string(),
                }],
                contract_ref: "docs/cli-profile-contract.md",
            },
            crate::tui::boundary_shell::band_catalog::value_for(
                PYTHON_CLI_PROFILE_ID,
                IntentId::Create,
                TaskFamilyId::Generic,
            )
            .unwrap(),
            crate::tui::boundary_shell::confirmation::ExecutionPins {
                planner_provider: "ollama".to_string(),
                planner_model: "planner".to_string(),
                executor_provider: "ollama".to_string(),
                executor_model: "executor".to_string(),
                preset: "profile".to_string(),
                think: None,
                openai_compatible_base_url: None,
                openai_compatible_context_budget: None,
            },
            PackSelection::None,
        )
        .unwrap();
        let mut missing_band = measured;
        missing_band.band_denominator = 0;
        missing_band.band_rate = UNMEASURED_LABEL.to_string();
        missing_band.band_arm = UNMEASURED_LABEL.to_string();
        missing_band.band_measurement = UNMEASURED_LABEL.to_string();
        missing_band.band_source = UNMEASURED_LABEL.to_string();
        assert!(!is_unmeasured_identity(&missing_band));
    }

    #[test]
    fn registered_unmeasured_identity_requires_the_unknown_family_and_supported_pair() {
        let workspace = tempfile::tempdir().unwrap();
        for &(profile, intent) in UNMEASURED_PAIRS {
            let band = unmeasured_band(profile, intent, "fixture");
            let identity = unmeasured_identity(
                workspace.path(),
                profile,
                intent,
                TaskFamilyId::Unknown,
                &band,
            );
            assert!(
                is_unmeasured_identity(&identity),
                "{profile} × {}",
                intent.as_str()
            );

            let measured_family = unmeasured_identity(
                workspace.path(),
                profile,
                intent,
                TaskFamilyId::Generic,
                &band,
            );
            assert!(
                !is_unmeasured_identity(&measured_family),
                "{profile} × {} with a measured family and zero denominator must stay refused",
                intent.as_str()
            );
        }

        for (profile, intent) in [
            (PYTHON_CLI_PROFILE_ID, IntentId::Fix),
            (DATA_PROFILE_ID, IntentId::Fix),
            (NEXTJS_PROFILE_ID, IntentId::Investigate),
        ] {
            let band = unmeasured_band(profile, intent, "fixture");
            let identity = unmeasured_identity(
                workspace.path(),
                profile,
                intent,
                TaskFamilyId::Unknown,
                &band,
            );
            assert!(
                !is_unmeasured_identity(&identity),
                "{profile} × {} must not be admitted",
                intent.as_str()
            );
        }
    }
}
