use std::sync::OnceLock;

use crate::planner::profile_manifest::{ManifestStatus, ManifestV1};
use crate::planner::required_checks::RequiredChecks;
use crate::planner::ultra_plan::{UltraPhase, UltraPlan};

const SOURCE: &str = include_str!("manifest.toml");
const PHASE_IDS: [&str; 3] = ["cli-scaffold", "cli-implementation", "cli-validation"];
const CHECK_IDS: [&str; 4] = [
    "cli_probe",
    "help_binding",
    "cli_output_claims",
    "cli_rerun_consistency",
];

pub(crate) const CARD_IDS: [&str; 4] = ["C1", "C2", "C3", "C4"];
pub(crate) const NOT_RUN_REASONS: [&str; 4] = [
    "required_check_not_run:C1",
    "required_check_not_run:C2",
    "required_check_not_run:C3",
    "required_check_not_run:C4",
];

#[derive(Debug, Clone, Copy)]
pub(crate) struct RequiredCheckSpec {
    pub card_id: &'static str,
    pub evidence_id: &'static str,
    pub not_run_reason: &'static str,
}

/// The python-cli required-check table, built structurally from the embedded
/// manifest `checks.c1`..`checks.c4`. The card (via the shared
/// `required_checks(intent, request)`) and the verdict (`classify`) both read
/// this table; a drift test checks it against the manifest and the card ids.
pub(crate) fn required_check_specs() -> &'static [RequiredCheckSpec] {
    static TABLE: OnceLock<Vec<RequiredCheckSpec>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let manifest = get();
        let mut specs = Vec::with_capacity(4);
        for (index, key) in ["c1", "c2", "c3", "c4"].into_iter().enumerate() {
            let check = manifest
                .checks
                .get(key)
                .and_then(|checks| checks.first())
                .unwrap_or_else(|| panic!("embedded CLI manifest missing {key}"));
            let evidence_id: &'static str = Box::leak(check.id.clone().into_boxed_str());
            specs.push(RequiredCheckSpec {
                card_id: CARD_IDS[index],
                evidence_id,
                not_run_reason: NOT_RUN_REASONS[index],
            });
        }
        specs
    })
}

pub(crate) fn required_checks(intent: &str, _request: &str) -> RequiredChecks {
    if intent != "create" {
        return crate::planner::required_checks::intent_required_checks(intent);
    }
    RequiredChecks::new(required_check_specs().iter().map(|spec| spec.card_id))
}

pub fn get() -> &'static ManifestV1 {
    static MANIFEST: OnceLock<ManifestV1> = OnceLock::new();
    MANIFEST.get_or_init(|| {
        let manifest =
            ManifestV1::from_toml(SOURCE).expect("embedded CLI manifest must parse and resolve");
        validate(&manifest).expect("embedded CLI manifest must satisfy the fixed contract");
        manifest
    })
}

pub fn preset_ultra_plan(goal: &str, style: &str, intent: &str) -> Option<UltraPlan> {
    let manifest = get();
    if style != manifest.plan.style || intent != manifest.plan.intent {
        return None;
    }
    Some(UltraPlan {
        goal: goal.to_string(),
        profile: manifest.plan.profile.clone(),
        style: style.to_string(),
        intent: intent.to_string(),
        phases: manifest
            .plan
            .phases
            .iter()
            .map(|phase| UltraPhase {
                id: phase.id.clone(),
                prompt: phase.prompt.replace("{goal}", goal),
            })
            .collect(),
    })
}

/// Artifact paths the profile declares in its embedded manifest: required
/// artifacts first, then every path of each declared artifact group. Used to
/// keep README/USAGE edits visible to the final-acceptance repair snapshot.
pub(crate) fn artifact_repair_paths() -> Vec<String> {
    let artifacts = &get().artifacts;
    let mut paths = artifacts.required.clone();
    for group in &artifacts.groups {
        for path in &group.paths {
            if !paths.contains(path) {
                paths.push(path.clone());
            }
        }
    }
    paths
}

pub fn guidance() -> String {
    get()
        .guidance
        .variants
        .values()
        .flat_map(|variant| variant.messages.values())
        .cloned()
        .collect::<Vec<_>>()
        .join("\n")
}

fn validate(manifest: &ManifestV1) -> Result<(), String> {
    if manifest.metadata.id != "python-cli"
        || manifest.plan.profile != "python-cli"
        || manifest.metadata.status != ManifestStatus::Admitted
    {
        return Err("CLI identity must be python-cli with admitted status".to_string());
    }
    let phases = manifest
        .plan
        .phases
        .iter()
        .map(|phase| phase.id.as_str())
        .collect::<Vec<_>>();
    if phases != PHASE_IDS {
        return Err(format!("CLI create phases are not fixed: {phases:?}"));
    }
    let checks = manifest
        .checks
        .values()
        .flatten()
        .map(|check| check.id.as_str())
        .collect::<Vec<_>>();
    if checks.len() != CHECK_IDS.len() || CHECK_IDS.iter().any(|id| !checks.contains(id)) {
        return Err(format!("CLI C1-C4 bindings are incomplete: {checks:?}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;

    #[derive(Deserialize)]
    struct MeasuredGuidanceFixture {
        observed_readme_usage: String,
        required_literal_example: String,
        forbidden_notation: String,
    }

    #[test]
    fn required_check_table_matches_embedded_manifest_and_card_ids() {
        let manifest = get();
        let specs = required_check_specs();
        assert_eq!(specs.len(), 4);
        assert_eq!(
            specs.iter().map(|spec| spec.card_id).collect::<Vec<_>>(),
            CARD_IDS
        );
        for (index, key) in ["c1", "c2", "c3", "c4"].into_iter().enumerate() {
            let manifest_id = manifest.checks[key][0].id.as_str();
            assert_eq!(specs[index].evidence_id, manifest_id);
            assert_eq!(specs[index].evidence_id, CHECK_IDS[index]);
            assert_eq!(
                specs[index].not_run_reason,
                format!("required_check_not_run:{}", CARD_IDS[index])
            );
            assert_eq!(specs[index].not_run_reason, NOT_RUN_REASONS[index]);
            let mut params = toml::map::Map::new();
            params.insert(
                "entry".to_string(),
                toml::Value::String("cli/main.py".to_string()),
            );
            params.insert(
                "usage_paths".to_string(),
                toml::Value::Array(vec![
                    toml::Value::String("README.md".to_string()),
                    toml::Value::String("USAGE.md".to_string()),
                ]),
            );
            params.insert("timeout_seconds".to_string(), toml::Value::Integer(5));
            assert!(
                crate::planner::capability_catalog::resolve(manifest_id, &params).is_ok(),
                "catalog missing {manifest_id}"
            );
        }
        let table: Vec<_> = required_checks("create", "build a CLI")
            .into_ids()
            .into_iter()
            .collect();
        assert_eq!(table, CARD_IDS);
        assert!(
            required_checks("fix", "fix a CLI")
                .ids()
                .iter()
                .all(|id| !CARD_IDS.contains(&id.as_str()))
        );
    }

    #[test]
    fn measured_placeholder_shape_is_answered_with_a_concrete_literal_example() {
        let fixture: MeasuredGuidanceFixture = serde_json::from_str(include_str!(
            "../../../../tests/corpus/apps/test0725_cli_elev_004/fixtures/uat-test0801-cli-luna-007/c1-guidance.json"
        ))
        .unwrap();
        let guidance = guidance();
        let plan = preset_ultra_plan("build the requested CLI", "default", "create").unwrap();
        let scaffold = &plan.phases[0].prompt;

        assert!(fixture.observed_readme_usage.contains('<'));
        for rendered in [guidance.as_str(), scaffold.as_str()] {
            assert!(
                rendered.contains(&fixture.required_literal_example),
                "{rendered}"
            );
            assert!(rendered.contains(&fixture.forbidden_notation), "{rendered}");
        }
    }
}
