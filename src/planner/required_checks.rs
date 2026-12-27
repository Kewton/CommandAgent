use crate::config::Config;
use crate::planner::adjudication::contract::intent_contract;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RequiredChecks {
    ids: Vec<String>,
}

impl RequiredChecks {
    pub fn new(ids: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            ids: ids.into_iter().map(Into::into).collect(),
        }
    }

    pub fn ids(&self) -> &[String] {
        &self.ids
    }

    pub fn into_ids(self) -> Vec<String> {
        self.ids
    }

    pub fn requires(&self, id: &str) -> bool {
        self.ids.iter().any(|value| value == id)
    }

    pub fn build(&self) -> bool {
        self.requires("build")
    }

    pub fn browser_route(&self) -> bool {
        self.requires("browser_route")
    }

    pub fn interaction_state(&self) -> bool {
        self.requires("interaction_state")
    }

    pub fn t1_testimony(&self) -> bool {
        self.requires("T1_testimony")
    }
}

pub(crate) fn intent_required_checks(intent: &str) -> RequiredChecks {
    intent_contract(intent)
        .map(|contract| {
            RequiredChecks::new(
                contract
                    .requirements
                    .iter()
                    .map(|requirement| requirement.id),
            )
        })
        .unwrap_or_default()
}

pub(crate) fn default_required_checks(
    profile_id: &str,
    intent: &str,
    _request: &str,
) -> RequiredChecks {
    if intent != "create" {
        return intent_required_checks(intent);
    }
    match profile_id {
        "data" => RequiredChecks::new(["E1", "E2", "E3", "E4"]),
        "python-cli" => RequiredChecks::new(["C1", "C2", "C3", "C4"]),
        "ingest" => RequiredChecks::new(["N1", "N2", "N3", "N4", "N5"]),
        _ => RequiredChecks::new(["create_acceptance"]),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequiredCheckObservation {
    pub check_id: String,
    pub applicable: bool,
    pub performed: bool,
}

impl RequiredCheckObservation {
    pub fn new(check_id: impl Into<String>, applicable: bool, performed: bool) -> Self {
        Self {
            check_id: check_id.into(),
            applicable,
            performed,
        }
    }
}

pub fn unmet(required: &RequiredChecks, observations: &[RequiredCheckObservation]) -> Vec<String> {
    required
        .ids()
        .iter()
        .filter(|id| {
            !observations.iter().any(|observation| {
                observation.check_id == **id && observation.applicable && observation.performed
            })
        })
        .map(|id| format!("required_check_not_run:{id}"))
        .collect()
}

pub fn testimony_performed(status: &str) -> bool {
    matches!(
        status,
        "pass" | "passed" | "claims_absent" | "partial" | "failed"
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRequiredIntent {
    pub intent: String,
    pub reason: Option<String>,
}

pub fn required_checks_for(profile: &str, intent: &str, request: &str) -> Vec<String> {
    let profile_id = crate::planner::profile::ProfileId::parse(profile);
    crate::planner::profile::ProfileRuntimeRegistry::resolve(&profile_id)
        .required_checks(intent, request)
        .into_ids()
}

pub fn profile_requires_browser_route(profile: &str) -> bool {
    let profile_id = crate::planner::profile::ProfileId::parse(profile);
    crate::planner::profile::ProfileRuntimeRegistry::resolve(&profile_id)
        .browser_release_gate_profile()
}

pub fn resolve_required_intent(config: &Config, intent: &str) -> ResolvedRequiredIntent {
    if intent != "recover" {
        return ResolvedRequiredIntent {
            intent: intent.to_string(),
            reason: None,
        };
    }
    match crate::planner::recovery_inspection::load(config) {
        Ok(Some(context)) => ResolvedRequiredIntent {
            intent: context.original_intent,
            reason: None,
        },
        Ok(None) => ResolvedRequiredIntent {
            intent: "create".to_string(),
            reason: Some("recovery_original_intent_unavailable:missing".to_string()),
        },
        Err(_) => ResolvedRequiredIntent {
            intent: "create".to_string(),
            reason: Some("recovery_original_intent_unavailable:invalid_record".to_string()),
        },
    }
}
