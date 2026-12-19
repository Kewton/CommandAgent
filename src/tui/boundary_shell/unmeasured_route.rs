use crate::planner::adjudication::contract::IntentId;
use crate::planner::profile_descriptor::{NEXTJS_PROFILE_ID, descriptor_for_name};

use super::band_catalog::{BandValue, NEXTJS_MEANING};
use super::confirmation::{ConfirmationIdentity, PackSelection};
use super::family_catalog::TaskFamilyId;
use super::route::{DeterministicResolution, DeterministicRouteResult, RouteBasis, RouteCandidate};

pub const UNMEASURED_LABEL: &str = "未計測";

static UNMEASURED_CREATE_BAND: BandValue = BandValue {
    profile: NEXTJS_PROFILE_ID,
    intent: IntentId::Create,
    family: TaskFamilyId::Unknown,
    full: 0,
    denominator: 0,
    display_rate: UNMEASURED_LABEL,
    arm: UNMEASURED_LABEL,
    measurement: UNMEASURED_LABEL,
    source: UNMEASURED_LABEL,
    full_meaning: NEXTJS_MEANING,
};

pub fn candidate_for(result: &DeterministicRouteResult) -> Option<RouteCandidate> {
    if result.resolution != DeterministicResolution::Ambiguous
        || result.candidates.is_empty()
        || result.observations.iter().any(is_family_observation)
        || !result.candidates.iter().all(is_create_candidate)
    {
        return None;
    }
    let descriptor = descriptor_for_name(NEXTJS_PROFILE_ID)?;
    Some(RouteCandidate {
        profile: descriptor.id.clone(),
        intent: IntentId::Create,
        family: TaskFamilyId::Unknown,
        bases: result
            .observations
            .iter()
            .cloned()
            .chain(std::iter::once(RouteBasis {
                rule: "gui.family.unmeasured",
                observation: UNMEASURED_LABEL.to_string(),
            }))
            .collect(),
        contract_ref: descriptor.contract_ref?,
    })
}

pub fn band_for(candidate: &RouteCandidate) -> Option<&'static BandValue> {
    (is_create_candidate(candidate) && candidate.family == TaskFamilyId::Unknown)
        .then_some(&UNMEASURED_CREATE_BAND)
        .or_else(|| super::generic_route::band_for(candidate))
}

pub fn is_unmeasured_identity(identity: &ConfirmationIdentity) -> bool {
    let nextjs_unmeasured = identity.draft_manifest.is_none()
        && identity.intent == IntentId::Create.as_str()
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
        && descriptor_for_name(&identity.profile)
            .is_some_and(|descriptor| descriptor.canonical == NEXTJS_PROFILE_ID);
    nextjs_unmeasured || is_generic_unmeasured_identity(identity)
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
        && matches!(&identity.pack, PackSelection::None)
}

fn is_create_candidate(candidate: &RouteCandidate) -> bool {
    candidate.intent == IntentId::Create
        && descriptor_for_name(candidate.profile.as_str())
            .is_some_and(|descriptor| descriptor.canonical == NEXTJS_PROFILE_ID)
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
    use crate::planner::profile_descriptor::PYTHON_CLI_PROFILE_ID;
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
            (PYTHON_CLI_PROFILE_ID, "Create a CLI tool"),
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
    fn missing_intent_evidence_is_not_silently_treated_as_create() {
        let workspace = tempfile::tempdir().unwrap();
        let result = deterministic_route(RouteRequest {
            request: "Polish the team homepage",
            workspace: workspace.path(),
            explicit: ExplicitRouteBinding {
                profile: Some(ProfileId::parse(NEXTJS_PROFILE_ID)),
                ..ExplicitRouteBinding::default()
            },
        });

        assert!(candidate_for(&result).is_none());
    }

    fn generic_identity(root: &std::path::Path) -> ConfirmationIdentity {
        use crate::tui::boundary_shell::confirmation::{ExecutionPins, PackSelection};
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
            },
            PackSelection::None,
        )
        .unwrap();
        identity.contract_checks =
            vec![super::super::generic_route::GENERIC_EXECUTION_HONESTY_CHECK.to_string()];
        identity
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
}
