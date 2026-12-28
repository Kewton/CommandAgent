use crate::config::Config;
use crate::minimal_loop::completion::CompletionContract;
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

    fn with_interaction_state(mut self) -> Self {
        if self.interaction_state() {
            return self;
        }
        let index = self
            .ids
            .iter()
            .position(|id| id == "T1_testimony")
            .unwrap_or(self.ids.len());
        self.ids.insert(index, "interaction_state".to_string());
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ContractRequirement {
    #[default]
    None,
    Known {
        capabilities: Vec<String>,
        evidence: Vec<String>,
    },
    Unreadable,
}

impl ContractRequirement {
    pub fn from_config(config: &Config) -> Self {
        match CompletionContract::load_for_config(config) {
            Ok(None) => Self::None,
            Ok(Some(contract)) => Self::from_bound_contract(&contract, false),
            Err(_) => Self::Unreadable,
        }
    }

    pub fn from_bound_contract(contract: &CompletionContract, generated: bool) -> Self {
        if generated {
            return Self::None;
        }
        Self::Known {
            capabilities: contract.required_capabilities.clone(),
            evidence: contract.required_evidence.clone(),
        }
    }

    fn adds_interaction(&self) -> bool {
        match self {
            Self::None | Self::Unreadable => false,
            Self::Known {
                capabilities,
                evidence,
            } => capabilities
                .iter()
                .chain(evidence.iter())
                .any(|name| is_interaction_requirement(name)),
        }
    }
}

pub fn is_interaction_requirement(name: &str) -> bool {
    matches!(
        name,
        "stateful_interaction"
            | "player_control"
            | "user_input_or_action"
            | "visible_state_change"
            | "persistence"
            | "adversary_or_challenge"
            | "progression_or_score"
            | "failure_or_collision_rule"
            | "browser_interaction"
            | "playable_ui"
            | "interactive_ui_source_evidence"
            | "visible_interactive_surface_evidence"
            | "user_input_handler_evidence"
            | "stateful_update_evidence"
            | "non_static_screen_evidence"
            | "persistence_evidence"
            | "challenge_or_adversary_evidence"
            | "score_or_progression_evidence"
            | "failure_or_collision_evidence"
    )
}

/// The one table decision: add `interaction_state` to a browser-checked
/// table when required interaction names are present or the contract is
/// unreadable, and report ids added because of a user-supplied contract.
pub fn resolve_required_checks_with_contract(
    base: RequiredChecks,
    capabilities: &[String],
    evidence: &[String],
    contract: &ContractRequirement,
) -> (RequiredChecks, Vec<String>) {
    if !base.browser_route() || base.interaction_state() {
        return (base, Vec::new());
    }
    let listed = capabilities
        .iter()
        .chain(evidence.iter())
        .any(|name| is_interaction_requirement(name));
    let unreadable = matches!(contract, ContractRequirement::Unreadable);
    if !listed && !unreadable {
        return (base, Vec::new());
    }
    let added_checks = if contract.adds_interaction() {
        vec!["interaction_state".to_string()]
    } else {
        Vec::new()
    };
    (base.with_interaction_state(), added_checks)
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
    _profile_id: &str,
    intent: &str,
    _request: &str,
) -> RequiredChecks {
    if intent != "create" {
        return intent_required_checks(intent);
    }
    RequiredChecks::new(["create_acceptance"])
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
