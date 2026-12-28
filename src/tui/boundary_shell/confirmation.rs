use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::{Config, OllamaThink};
use crate::planner::pack::catalog::PackLocator;
use crate::planner::pack::catalog::PackSource;
use crate::planner::profile::{ProfileId, ProfileRuntimeRegistry};
use crate::planner::required_checks::{ContractRequirement, resolve_required_checks_with_contract};

use super::band_catalog::BandValue;
use super::route::RouteCandidate;

const CONFIRMATION_SCHEMA_VERSION: u8 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionPins {
    pub planner_provider: String,
    pub planner_model: String,
    pub executor_provider: String,
    pub executor_model: String,
    pub preset: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub think: Option<OllamaThink>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub openai_compatible_base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub openai_compatible_context_budget: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "selection", rename_all = "snake_case", deny_unknown_fields)]
pub enum PackSelection {
    None,
    Pinned {
        id: String,
        version: String,
        hash: String,
        point: String,
        #[serde(default)]
        source: PackSource,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DraftManifestIdentity {
    pub source: String,
    pub path: String,
    pub hash: String,
    pub assurance_ceiling: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_profile: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfirmationIdentity {
    pub request: String,
    pub workspace: String,
    pub profile: String,
    pub intent: String,
    pub task_family: String,
    pub route_bases: Vec<String>,
    pub contract_ref: String,
    pub contract_checks: Vec<String>,
    pub band_full: u16,
    pub band_denominator: u16,
    pub band_rate: String,
    pub band_arm: String,
    pub band_measurement: String,
    pub band_source: String,
    pub full_meaning: String,
    pub pins: ExecutionPins,
    pub pack: PackSelection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_manifest: Option<DraftManifestIdentity>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub declared_verify: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub profile_inference_suppressed: String,
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub recovery_plan_auto_runs: u8,
}

impl ConfirmationIdentity {
    pub fn new(
        request: String,
        workspace: &Path,
        route: &RouteCandidate,
        band: &BandValue,
        pins: ExecutionPins,
        pack: PackSelection,
    ) -> anyhow::Result<Self> {
        super::pack_catalog::validate_selection(
            route.profile.as_str(),
            route.intent.as_str(),
            &pack,
        )?;
        Self::from_validated(request, workspace, route, band, pins, pack)
    }

    pub fn new_with_locator(
        request: String,
        workspace: &Path,
        route: &RouteCandidate,
        band: &BandValue,
        pins: ExecutionPins,
        pack: PackSelection,
        locator: &PackLocator,
    ) -> anyhow::Result<Self> {
        super::pack_catalog::validate_selection_with_locator(
            route.profile.as_str(),
            route.intent.as_str(),
            &pack,
            locator,
        )?;
        Self::from_validated(request, workspace, route, band, pins, pack)
    }

    fn from_validated(
        request: String,
        workspace: &Path,
        route: &RouteCandidate,
        band: &BandValue,
        pins: ExecutionPins,
        pack: PackSelection,
    ) -> anyhow::Result<Self> {
        let workspace = workspace
            .canonicalize()
            .with_context(|| format!("canonicalize workspace {}", workspace.display()))?;
        let contract_checks = contract_checks(
            &route.profile,
            route.intent.as_str(),
            &request,
            &ContractRequirement::None,
        );
        Ok(Self {
            request,
            workspace: workspace.to_string_lossy().into_owned(),
            profile: route.profile.to_string(),
            intent: route.intent.as_str().to_string(),
            task_family: route.family.to_string(),
            route_bases: route
                .bases
                .iter()
                .map(|basis| format!("{}={}", basis.rule, basis.observation))
                .collect(),
            contract_ref: route.contract_ref.to_string(),
            contract_checks,
            band_full: band.full,
            band_denominator: band.denominator,
            band_rate: band.display_rate.to_string(),
            band_arm: band.arm.to_string(),
            band_measurement: band.measurement.to_string(),
            band_source: band.source.to_string(),
            full_meaning: band.full_meaning.to_string(),
            pins,
            pack,
            draft_manifest: None,
            declared_verify: Vec::new(),
            profile_inference_suppressed: String::new(),
            recovery_plan_auto_runs: 0,
        })
    }

    pub fn new_draft(
        request: String,
        workspace: &Path,
        route: &RouteCandidate,
        pins: ExecutionPins,
        pack: PackSelection,
        profile: &crate::planner::extension_profiles::ExtensionProfile,
    ) -> anyhow::Result<Self> {
        if !matches!(pack, PackSelection::None) {
            bail!("draft profiles fix the pack selection to none");
        }
        Self::from_validated_draft(request, workspace, route, pins, pack, profile)
    }

    pub fn new_draft_with_locator(
        request: String,
        workspace: &Path,
        route: &RouteCandidate,
        pins: ExecutionPins,
        pack: PackSelection,
        profile: &crate::planner::extension_profiles::ExtensionProfile,
        locator: &PackLocator,
    ) -> anyhow::Result<Self> {
        super::pack_catalog::validate_selection_with_locator(
            route.profile.as_str(),
            route.intent.as_str(),
            &pack,
            locator,
        )?;
        Self::from_validated_draft(request, workspace, route, pins, pack, profile)
    }

    fn from_validated_draft(
        request: String,
        workspace: &Path,
        route: &RouteCandidate,
        pins: ExecutionPins,
        pack: PackSelection,
        profile: &crate::planner::extension_profiles::ExtensionProfile,
    ) -> anyhow::Result<Self> {
        let workspace = workspace
            .canonicalize()
            .with_context(|| format!("canonicalize workspace {}", workspace.display()))?;
        Ok(Self {
            request,
            workspace: workspace.to_string_lossy().into_owned(),
            profile: route.profile.to_string(),
            intent: route.intent.as_str().to_string(),
            task_family: route.family.to_string(),
            route_bases: route
                .bases
                .iter()
                .map(|basis| format!("{}={}", basis.rule, basis.observation))
                .collect(),
            contract_ref: route.contract_ref.to_string(),
            contract_checks: profile.contract_checks.clone(),
            band_full: 0,
            band_denominator: 0,
            band_rate: "未計測".to_string(),
            band_arm: "draft / 未承認".to_string(),
            band_measurement: "未計測".to_string(),
            band_source: "未計測".to_string(),
            full_meaning:
                "manifest の全必須チェックに合格しても、未承認プロファイルの保証上限は static"
                    .to_string(),
            pins,
            pack,
            draft_manifest: Some(DraftManifestIdentity {
                source: profile.source.as_str().to_string(),
                path: profile.manifest_path.to_string(),
                hash: profile.manifest_hash.to_string(),
                assurance_ceiling: profile.assurance_ceiling().to_string(),
                base_profile: profile.base_profile.map(str::to_string),
            }),
            declared_verify: Vec::new(),
            profile_inference_suppressed: String::new(),
            recovery_plan_auto_runs: 0,
        })
    }

    pub fn apply_card_contract_context(&mut self, context: Option<&super::GateOneContractContext>) {
        if self.draft_manifest.is_some() {
            return;
        }
        let Some(context) = context else {
            return;
        };
        self.contract_checks = contract_checks(
            &ProfileId::parse(&self.profile),
            &self.intent,
            &context.goal,
            &context.requirement,
        );
    }

    pub fn card_hash(&self) -> anyhow::Result<String> {
        // Preserve schema-v1 admitted-pin hashes. The source is still explicit
        // in new records and is fixed indirectly by exact catalog admission;
        // repository and local sources remain part of their new card hashes.
        if let Some(hash) = self.legacy_card_hash()? {
            return Ok(hash);
        }
        let bytes = serde_json::to_vec(self)?;
        Ok(sha256(&bytes))
    }

    fn legacy_card_hash(&self) -> anyhow::Result<Option<String>> {
        if self.recovery_plan_auto_runs != 0
            || !self.declared_verify.is_empty()
            || !self.profile_inference_suppressed.is_empty()
        {
            return Ok(None);
        }
        let PackSelection::Pinned {
            id,
            version,
            hash,
            point,
            source: PackSource::Admitted,
        } = &self.pack
        else {
            return Ok(None);
        };
        let legacy = LegacyConfirmationIdentity {
            request: &self.request,
            workspace: &self.workspace,
            profile: &self.profile,
            intent: &self.intent,
            task_family: &self.task_family,
            route_bases: &self.route_bases,
            contract_ref: &self.contract_ref,
            contract_checks: &self.contract_checks,
            band_full: self.band_full,
            band_denominator: self.band_denominator,
            band_rate: &self.band_rate,
            band_arm: &self.band_arm,
            band_measurement: &self.band_measurement,
            band_source: &self.band_source,
            full_meaning: &self.full_meaning,
            pins: &self.pins,
            pack: LegacyPackSelection::Pinned {
                id,
                version,
                hash,
                point,
            },
        };
        Ok(Some(sha256(&serde_json::to_vec(&legacy)?)))
    }
}

const fn is_zero_u8(value: &u8) -> bool {
    *value == 0
}

#[derive(Serialize)]
#[serde(tag = "selection", rename_all = "snake_case")]
enum LegacyPackSelection<'a> {
    Pinned {
        id: &'a str,
        version: &'a str,
        hash: &'a str,
        point: &'a str,
    },
}

#[derive(Serialize)]
struct LegacyConfirmationIdentity<'a> {
    request: &'a str,
    workspace: &'a str,
    profile: &'a str,
    intent: &'a str,
    task_family: &'a str,
    route_bases: &'a [String],
    contract_ref: &'a str,
    contract_checks: &'a [String],
    band_full: u16,
    band_denominator: u16,
    band_rate: &'a str,
    band_arm: &'a str,
    band_measurement: &'a str,
    band_source: &'a str,
    full_meaning: &'a str,
    pins: &'a ExecutionPins,
    pack: LegacyPackSelection<'a>,
}

fn contract_checks(
    profile: &ProfileId,
    intent: &str,
    goal: &str,
    contract: &ContractRequirement,
) -> Vec<String> {
    let base = ProfileRuntimeRegistry::resolve(profile).required_checks(intent, goal);
    let (capabilities, evidence): (&[String], &[String]) = match contract {
        ContractRequirement::Known {
            capabilities,
            evidence,
        } => (capabilities, evidence),
        ContractRequirement::None | ContractRequirement::Unreadable => (&[], &[]),
    };
    resolve_required_checks_with_contract(base, capabilities, evidence, contract)
        .0
        .into_ids()
}

pub fn card_goal_for_dispatch(config: &Config, profile: &str, request: &str) -> String {
    let line = format!("/ultra-plan-run --profile {profile} {request}");
    crate::tui::slash::parse_slash(&line, config)
        .map(|parsed| parsed.goal)
        .unwrap_or_else(|_| request.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfirmationRecord {
    schema_version: u8,
    card_hash: String,
    confirmed_at_epoch: u64,
    identity: ConfirmationIdentity,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmedDispatch {
    record_path: PathBuf,
    card_hash: String,
    identity: ConfirmationIdentity,
}

impl ConfirmedDispatch {
    pub fn record_path(&self) -> &Path {
        &self.record_path
    }

    pub fn card_hash(&self) -> &str {
        &self.card_hash
    }

    pub fn identity(&self) -> &ConfirmationIdentity {
        &self.identity
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        let record = read_record(&self.record_path)?;
        if record.schema_version != CONFIRMATION_SCHEMA_VERSION
            || record.card_hash != self.card_hash
            || record.identity != self.identity
            || record.identity.card_hash()? != self.card_hash
        {
            bail!("persisted confirmation record does not match the frozen Gate 1 card");
        }
        Ok(())
    }
}

pub fn persist_confirmation(
    root: &Path,
    identity: &ConfirmationIdentity,
    expected_hash: &str,
) -> anyhow::Result<ConfirmedDispatch> {
    let actual_hash = identity.card_hash()?;
    if actual_hash != expected_hash {
        bail!("Gate 1 card changed before confirmation");
    }
    refuse_secret_identity(identity)?;
    std::fs::create_dir_all(root)
        .with_context(|| format!("create confirmation directory {}", root.display()))?;
    let record_path = root.join(format!(
        "{}.json",
        expected_hash.trim_start_matches("sha256:")
    ));
    let record = ConfirmationRecord {
        schema_version: CONFIRMATION_SCHEMA_VERSION,
        card_hash: expected_hash.to_string(),
        confirmed_at_epoch: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("system time before UNIX epoch")?
            .as_secs(),
        identity: identity.clone(),
    };
    if record_path.exists() {
        let existing = read_record(&record_path)?;
        if existing.card_hash != record.card_hash || existing.identity != record.identity {
            bail!("confirmation hash collision or stale confirmation record");
        }
    } else {
        let bytes = serde_json::to_vec_pretty(&record)?;
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&record_path)
            .with_context(|| format!("create confirmation record {}", record_path.display()))?;
        file.write_all(&bytes)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
    }
    let confirmed = ConfirmedDispatch {
        record_path,
        card_hash: expected_hash.to_string(),
        identity: identity.clone(),
    };
    confirmed.validate()?;
    Ok(confirmed)
}

/// Refuse to persist a confirmation whose identity still contains a registered
/// secret. The identity is the hash source, so it is refused rather than
/// rewritten: replacing the text after hashing would break the card binding and
/// forge an approval.
///
/// The check runs on each field's raw value, not on the serialized JSON, so an
/// escaped secret (`"`/`\`) is still recognised.
fn refuse_secret_identity(identity: &ConfirmationIdentity) -> anyhow::Result<()> {
    let Some(context) = crate::sensitive_data::current() else {
        return Ok(());
    };
    if context.is_empty() {
        return Ok(());
    }
    for (field, value) in identity_fields(identity) {
        context
            .refuse_identity(&field, value)
            .map_err(|refusal| anyhow::anyhow!("{refusal}"))?;
    }
    Ok(())
}

/// Every free-text field of an identity, including the nested pins/pack/manifest
/// strings, as `(field name, raw value)` pairs.
fn identity_fields(identity: &ConfirmationIdentity) -> Vec<(String, &str)> {
    let mut fields = vec![
        ("request".to_string(), identity.request.as_str()),
        ("workspace".to_string(), identity.workspace.as_str()),
        ("profile".to_string(), identity.profile.as_str()),
        ("intent".to_string(), identity.intent.as_str()),
        ("task_family".to_string(), identity.task_family.as_str()),
        ("contract_ref".to_string(), identity.contract_ref.as_str()),
        ("band_rate".to_string(), identity.band_rate.as_str()),
        ("band_arm".to_string(), identity.band_arm.as_str()),
        (
            "band_measurement".to_string(),
            identity.band_measurement.as_str(),
        ),
        ("band_source".to_string(), identity.band_source.as_str()),
        ("full_meaning".to_string(), identity.full_meaning.as_str()),
        (
            "pins.planner_provider".to_string(),
            identity.pins.planner_provider.as_str(),
        ),
        (
            "pins.planner_model".to_string(),
            identity.pins.planner_model.as_str(),
        ),
        (
            "pins.executor_provider".to_string(),
            identity.pins.executor_provider.as_str(),
        ),
        (
            "pins.executor_model".to_string(),
            identity.pins.executor_model.as_str(),
        ),
        ("pins.preset".to_string(), identity.pins.preset.as_str()),
    ];
    if let Some(base_url) = identity.pins.openai_compatible_base_url.as_deref() {
        fields.push(("pins.openai_compatible_base_url".to_string(), base_url));
    }
    for (index, value) in identity.route_bases.iter().enumerate() {
        fields.push((format!("route_bases[{index}]"), value.as_str()));
    }
    for (index, value) in identity.contract_checks.iter().enumerate() {
        fields.push((format!("contract_checks[{index}]"), value.as_str()));
    }
    if let PackSelection::Pinned {
        id,
        version,
        hash,
        point,
        ..
    } = &identity.pack
    {
        fields.push(("pack.id".to_string(), id.as_str()));
        fields.push(("pack.version".to_string(), version.as_str()));
        fields.push(("pack.hash".to_string(), hash.as_str()));
        fields.push(("pack.point".to_string(), point.as_str()));
    }
    for (index, value) in identity.declared_verify.iter().enumerate() {
        fields.push((format!("declared_verify[{index}]"), value.as_str()));
    }
    if !identity.profile_inference_suppressed.is_empty() {
        fields.push((
            "profile_inference_suppressed".to_string(),
            identity.profile_inference_suppressed.as_str(),
        ));
    }
    if let Some(manifest) = identity.draft_manifest.as_ref() {
        fields.push((
            "draft_manifest.source".to_string(),
            manifest.source.as_str(),
        ));
        fields.push(("draft_manifest.path".to_string(), manifest.path.as_str()));
        fields.push(("draft_manifest.hash".to_string(), manifest.hash.as_str()));
        fields.push((
            "draft_manifest.assurance_ceiling".to_string(),
            manifest.assurance_ceiling.as_str(),
        ));
        if let Some(base) = manifest.base_profile.as_deref() {
            fields.push(("draft_manifest.base_profile".to_string(), base));
        }
    }
    fields
}

pub(crate) struct ConfirmationInspection {
    pub damaged_count: usize,
    pub first_damaged: Option<PathBuf>,
}

pub(crate) fn inspect_confirmation_root(root: &Path) -> anyhow::Result<ConfirmationInspection> {
    if !root.is_dir() {
        return Ok(ConfirmationInspection {
            damaged_count: 0,
            first_damaged: None,
        });
    }
    let mut damaged_paths = Vec::new();
    for entry in std::fs::read_dir(root)
        .with_context(|| format!("read confirmation directory {}", root.display()))?
    {
        let path = entry?.path();
        if path.extension().and_then(|value| value.to_str()) != Some("json") {
            continue;
        }
        if load_confirmation_file(&path).is_err() {
            damaged_paths.push(path);
        }
    }
    damaged_paths.sort();
    Ok(ConfirmationInspection {
        damaged_count: damaged_paths.len(),
        first_damaged: damaged_paths.into_iter().next(),
    })
}

pub(crate) fn is_valid_card_hash(card_hash: &str) -> bool {
    let Some(hex) = card_hash.strip_prefix("sha256:") else {
        return false;
    };
    hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(crate) fn load_confirmation_by_card_hash(
    root: &Path,
    card_hash: &str,
) -> anyhow::Result<Option<ConfirmedDispatch>> {
    if !is_valid_card_hash(card_hash) {
        return Ok(None);
    }
    let hex = card_hash.trim_start_matches("sha256:");
    let path = root.join(format!("{hex}.json"));
    if !path.is_file() {
        return Ok(None);
    }
    let record = read_record(&path)?;
    if record.card_hash != card_hash {
        bail!("persisted confirmation record card hash does not match its canonical name");
    }
    let confirmed = ConfirmedDispatch {
        record_path: path,
        card_hash: card_hash.to_string(),
        identity: record.identity,
    };
    confirmed.validate()?;
    Ok(Some(confirmed))
}

fn load_confirmation_file(path: &Path) -> anyhow::Result<ConfirmedDispatch> {
    let record = read_record(path)?;
    if record.schema_version != CONFIRMATION_SCHEMA_VERSION {
        bail!("unsupported confirmation schema version");
    }
    let confirmed = ConfirmedDispatch {
        record_path: path.to_path_buf(),
        card_hash: record.card_hash,
        identity: record.identity,
    };
    confirmed.validate()?;
    let expected_name = format!(
        "{}.json",
        confirmed.card_hash().trim_start_matches("sha256:")
    );
    if path.file_name().and_then(|name| name.to_str()) != Some(expected_name.as_str()) {
        bail!("confirmation record name does not match its card hash");
    }
    Ok(confirmed)
}

pub fn load_latest_confirmation(root: &Path) -> anyhow::Result<Option<ConfirmedDispatch>> {
    if !root.is_dir() {
        return Ok(None);
    }
    let mut latest: Option<(u64, PathBuf, ConfirmationRecord)> = None;
    for entry in std::fs::read_dir(root)
        .with_context(|| format!("read confirmation directory {}", root.display()))?
    {
        let path = entry?.path();
        if path.extension().and_then(|value| value.to_str()) != Some("json") {
            continue;
        }
        let record = read_record(&path)?;
        if latest
            .as_ref()
            .is_none_or(|(epoch, _, _)| record.confirmed_at_epoch > *epoch)
        {
            latest = Some((record.confirmed_at_epoch, path, record));
        }
    }
    let Some((_, record_path, record)) = latest else {
        return Ok(None);
    };
    let confirmed = ConfirmedDispatch {
        record_path,
        card_hash: record.card_hash,
        identity: record.identity,
    };
    confirmed.validate()?;
    Ok(Some(confirmed))
}

fn read_record(path: &Path) -> anyhow::Result<ConfirmationRecord> {
    let bytes = std::fs::read(path)
        .with_context(|| format!("read confirmation record {}", path.display()))?;
    serde_json::from_slice(&bytes)
        .with_context(|| format!("parse confirmation record {}", path.display()))
}

fn sha256(bytes: &[u8]) -> String {
    let mut digest = Sha256::new();
    digest.update(bytes);
    format!("sha256:{:x}", digest.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn required_checks_depend_on_profile_and_intent_not_family() {
        use crate::planner::profile::ProfileId;
        use crate::tui::boundary_shell::family_catalog::TASK_FAMILY_CATALOG;
        use crate::tui::boundary_shell::route::RouteCandidate;

        let make =
            |profile: &str, intent: crate::planner::adjudication::contract::IntentId, family| {
                RouteCandidate {
                    profile: ProfileId::parse(profile),
                    intent,
                    family,
                    bases: Vec::new(),
                    contract_ref: "fixture",
                }
            };
        let request = "fixture";
        for entry in TASK_FAMILY_CATALOG {
            let route = make(entry.profile, entry.intent, entry.id);
            let family_checks = contract_checks(
                &route.profile,
                route.intent.as_str(),
                request,
                &ContractRequirement::None,
            );
            let route = make(
                entry.profile,
                entry.intent,
                crate::tui::boundary_shell::family_catalog::TaskFamilyId::Unknown,
            );
            let unknown_checks = contract_checks(
                &route.profile,
                route.intent.as_str(),
                request,
                &ContractRequirement::None,
            );
            assert_eq!(family_checks, unknown_checks, "{entry:?}");
        }
        let expected = |profile: &str, intent: crate::planner::adjudication::contract::IntentId| {
            let route = make(
                profile,
                intent,
                crate::tui::boundary_shell::family_catalog::TaskFamilyId::Unknown,
            );
            contract_checks(
                &route.profile,
                route.intent.as_str(),
                request,
                &ContractRequirement::None,
            )
        };
        use crate::planner::adjudication::contract::IntentId;
        assert_eq!(
            expected("nextjs", IntentId::Create),
            vec![
                "build",
                "browser_route",
                "interaction_state",
                "T1_testimony"
            ]
        );
        assert_eq!(
            expected("python-cli", IntentId::Create),
            vec!["C1", "C2", "C3", "C4"]
        );
        assert_eq!(
            expected("data", IntentId::Create),
            vec!["E1", "E2", "E3", "E4"]
        );
        assert_eq!(
            expected("ingest", IntentId::Create),
            vec!["N1", "N2", "N3", "N4", "N5"]
        );
    }

    #[test]
    fn legacy_execution_pins_round_trip_without_a_think_field() {
        let legacy = r#"{"planner_provider":"ollama","planner_model":"planner","executor_provider":"ollama","executor_model":"executor","preset":"profile"}"#;
        let pins: ExecutionPins = serde_json::from_str(legacy).unwrap();

        assert_eq!(pins.think, None);
        assert_eq!(serde_json::to_string(&pins).unwrap(), legacy);
    }

    #[test]
    fn strict_record_rejects_unknown_fields() {
        let fixture = br#"{
          "schema_version": 1,
          "card_hash": "sha256:x",
          "confirmed_at_epoch": 1,
          "identity": {},
          "unexpected": true
        }"#;
        assert!(serde_json::from_slice::<ConfirmationRecord>(fixture).is_err());
    }

    #[test]
    fn legacy_pinned_record_without_source_loads_as_admitted() {
        let dir = tempfile::tempdir().unwrap();
        let identity = ConfirmationIdentity {
            request: "create a CLI".to_string(),
            workspace: dir.path().display().to_string(),
            profile: "python-cli".to_string(),
            intent: "create".to_string(),
            task_family: "stats".to_string(),
            route_bases: vec!["fixture=stats".to_string()],
            contract_ref: "docs/cli-profile-contract.md".to_string(),
            contract_checks: vec!["C1".to_string()],
            band_full: 0,
            band_denominator: 3,
            band_rate: "0%".to_string(),
            band_arm: "fixture".to_string(),
            band_measurement: "2026-08-19".to_string(),
            band_source: "fixture.md".to_string(),
            full_meaning: "all checks pass".to_string(),
            pins: ExecutionPins {
                planner_provider: "ollama".to_string(),
                planner_model: "planner".to_string(),
                executor_provider: "ollama".to_string(),
                executor_model: "executor".to_string(),
                preset: "profile".to_string(),
                think: None,
                openai_compatible_base_url: None,
                openai_compatible_context_budget: None,
            },
            pack: PackSelection::Pinned {
                id: "cli-assist".to_string(),
                version: "1.1.0".to_string(),
                hash: crate::planner::pack::catalog::ADMITTED_PACKS[1]
                    .hash
                    .to_string(),
                point: "cli-validation".to_string(),
                source: PackSource::Admitted,
            },
            draft_manifest: None,
            declared_verify: Vec::new(),
            profile_inference_suppressed: String::new(),
            recovery_plan_auto_runs: 0,
        };
        assert!(crate::planner::pack::catalog::is_admitted(
            PackSource::Admitted,
            &identity.profile,
            &identity.intent,
            "cli-assist",
            "1.1.0",
            crate::planner::pack::catalog::ADMITTED_PACKS[1].hash,
            "cli-validation",
        ));
        let legacy_hash = identity.legacy_card_hash().unwrap().unwrap();
        assert_eq!(identity.card_hash().unwrap(), legacy_hash);
        let mut declared = identity.clone();
        declared.declared_verify = vec!["cargo test".to_string()];
        assert!(declared.legacy_card_hash().unwrap().is_none());
        assert_ne!(declared.card_hash().unwrap(), legacy_hash);
        let mut suppressed = identity.clone();
        suppressed.profile_inference_suppressed = "nextjs".to_string();
        assert!(suppressed.legacy_card_hash().unwrap().is_none());
        assert_ne!(suppressed.card_hash().unwrap(), legacy_hash);
        let mut automatic = identity.clone();
        automatic.recovery_plan_auto_runs = 1;
        assert_ne!(automatic.card_hash().unwrap(), legacy_hash);
        assert!(automatic.legacy_card_hash().unwrap().is_none());
        let legacy_identity = match &identity.pack {
            PackSelection::Pinned {
                id,
                version,
                hash,
                point,
                ..
            } => LegacyConfirmationIdentity {
                request: &identity.request,
                workspace: &identity.workspace,
                profile: &identity.profile,
                intent: &identity.intent,
                task_family: &identity.task_family,
                route_bases: &identity.route_bases,
                contract_ref: &identity.contract_ref,
                contract_checks: &identity.contract_checks,
                band_full: identity.band_full,
                band_denominator: identity.band_denominator,
                band_rate: &identity.band_rate,
                band_arm: &identity.band_arm,
                band_measurement: &identity.band_measurement,
                band_source: &identity.band_source,
                full_meaning: &identity.full_meaning,
                pins: &identity.pins,
                pack: LegacyPackSelection::Pinned {
                    id,
                    version,
                    hash,
                    point,
                },
            },
            PackSelection::None => unreachable!(),
        };
        #[derive(Serialize)]
        struct LegacyRecord<'a> {
            schema_version: u8,
            card_hash: &'a str,
            confirmed_at_epoch: u64,
            identity: LegacyConfirmationIdentity<'a>,
        }
        let record = LegacyRecord {
            schema_version: CONFIRMATION_SCHEMA_VERSION,
            card_hash: &legacy_hash,
            confirmed_at_epoch: 1,
            identity: legacy_identity,
        };
        let records = dir.path().join("records");
        std::fs::create_dir_all(&records).unwrap();
        let record_bytes = serde_json::to_vec_pretty(&record).unwrap();
        assert!(!String::from_utf8_lossy(&record_bytes).contains("\"source\":"));
        std::fs::write(records.join("legacy.json"), record_bytes).unwrap();

        let loaded = load_latest_confirmation(&records).unwrap().unwrap();
        assert_eq!(loaded.identity(), &identity);
        assert_eq!(loaded.card_hash(), legacy_hash);
        loaded.validate().unwrap();
    }
}
