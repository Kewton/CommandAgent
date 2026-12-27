use std::collections::BTreeSet;
use std::path::Path;

use crate::planner::adjudication::contract::{IntentId, intent_contract};
use crate::planner::profile::ProfileId;
use crate::planner::profile_descriptor::{
    DATA_PROFILE_ID, INGEST_PROFILE_ID, NEXTJS_PROFILE_ID, PROFILE_DESCRIPTORS,
    PYTHON_CLI_PROFILE_ID, descriptor_for_name,
};
use crate::planner::profile_manifest::ManifestStatus;

use super::band_catalog::{BandValue, value_for};
use super::family_catalog::{TASK_FAMILY_CATALOG, TaskFamilyId};

const MAX_INVENTORY_ENTRIES: usize = 256;
const MAX_INVENTORY_DEPTH: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteBasis {
    pub rule: &'static str,
    pub observation: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteCandidate {
    pub profile: ProfileId,
    pub intent: IntentId,
    pub family: TaskFamilyId,
    pub bases: Vec<RouteBasis>,
    pub contract_ref: &'static str,
}

impl RouteCandidate {
    pub fn band(&self) -> Option<&'static BandValue> {
        let band_key = descriptor_for_name(route_profile_name(&self.profile))?.band_key?;
        value_for(band_key, self.intent, self.family)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeterministicResolution {
    Unique,
    Ambiguous,
    Unknown,
    ContradictoryExplicitBinding,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteWord {
    pub word: String,
    pub as_binding: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeterministicRouteResult {
    pub resolution: DeterministicResolution,
    pub candidates: Vec<RouteCandidate>,
    pub observations: Vec<RouteBasis>,
    pub inventory_omitted: usize,
    /// Rule-table tokens read from the request/workspace, and what they were read as.
    pub words_read: Vec<RouteWord>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExplicitRouteBinding {
    pub profile: Option<ProfileId>,
    pub intent: Option<IntentId>,
    pub family: Option<TaskFamilyId>,
}

pub struct RouteRequest<'a> {
    pub request: &'a str,
    pub workspace: &'a Path,
    pub explicit: ExplicitRouteBinding,
}

pub fn admitted_profiles() -> Vec<ProfileId> {
    PROFILE_DESCRIPTORS
        .iter()
        .filter(|profile| (profile.admission)() == ManifestStatus::Admitted)
        .map(|profile| profile.id.clone())
        .collect()
}

pub fn deterministic_route(request: RouteRequest<'_>) -> DeterministicRouteResult {
    deterministic_route_with_top_level_exclusions(request, &[])
}

pub fn deterministic_route_excluding_top_level(
    request: RouteRequest<'_>,
    excluded: &[&str],
) -> DeterministicRouteResult {
    deterministic_route_with_top_level_exclusions(request, excluded)
}

fn deterministic_route_with_top_level_exclusions(
    request: RouteRequest<'_>,
    excluded: &[&str],
) -> DeterministicRouteResult {
    let inventory = bounded_inventory(request.workspace, excluded);
    if let Some(profile) = request.explicit.profile.as_ref()
        && let Some(extension) =
            crate::planner::extension_profiles::find(route_profile_name(profile))
    {
        let mut observations = vec![
            RouteBasis {
                rule: "explicit.profile",
                observation: extension.id.to_string(),
            },
            RouteBasis {
                rule: "profile.manifest",
                observation: extension.manifest_hash.to_string(),
            },
        ];
        if let Some(intent) = request.explicit.intent {
            observations.push(RouteBasis {
                rule: "explicit.intent",
                observation: intent.as_str().to_string(),
            });
        }
        if let Some(family) = request.explicit.family {
            observations.push(RouteBasis {
                rule: "explicit.family",
                observation: family.to_string(),
            });
        }
        let conflicts = request
            .explicit
            .intent
            .is_some_and(|intent| intent != extension.intent)
            || request
                .explicit
                .family
                .is_some_and(|family| family != extension.task_family);
        return DeterministicRouteResult {
            resolution: if conflicts {
                DeterministicResolution::ContradictoryExplicitBinding
            } else {
                DeterministicResolution::Unique
            },
            candidates: if conflicts {
                Vec::new()
            } else {
                vec![RouteCandidate {
                    profile: extension.profile_id(),
                    intent: extension.intent,
                    family: extension.task_family,
                    bases: observations.clone(),
                    contract_ref: extension.manifest_path,
                }]
            },
            observations,
            inventory_omitted: inventory.omitted,
            words_read: Vec::new(),
        };
    }
    let mut observations = Vec::new();
    let mut words_read = Vec::new();
    let mut profiles = BTreeSet::new();
    let mut intents = BTreeSet::new();
    let mut families = BTreeSet::new();

    if let Some(profile) = request.explicit.profile.clone() {
        let canonical = route_profile_name(&profile).to_string();
        observations.push(RouteBasis {
            rule: "explicit.profile",
            observation: profile.to_string(),
        });
        words_read.push(RouteWord {
            word: "explicit.profile".to_string(),
            as_binding: format!("profile:{canonical}"),
        });
        profiles.insert(canonical);
    }
    if let Some(intent) = request.explicit.intent {
        observations.push(RouteBasis {
            rule: "explicit.intent",
            observation: intent.as_str().to_string(),
        });
        words_read.push(RouteWord {
            word: "explicit.intent".to_string(),
            as_binding: format!("intent:{}", intent.as_str()),
        });
        intents.insert(intent.as_str().to_string());
    }
    if let Some(family) = request.explicit.family {
        observations.push(RouteBasis {
            rule: "explicit.family",
            observation: family.to_string(),
        });
        words_read.push(RouteWord {
            word: "explicit.family".to_string(),
            as_binding: format!("family:{}", family.as_str()),
        });
        families.insert(family);
    }

    observe_workspace(
        &inventory.paths,
        &mut profiles,
        &mut observations,
        &mut words_read,
    );
    observe_request(
        request.request,
        request.explicit.intent.is_none(),
        &mut profiles,
        &mut intents,
        &mut observations,
        &mut words_read,
    );
    observe_families(
        request.request,
        &inventory.paths,
        &mut families,
        &mut observations,
        &mut words_read,
    );

    let admitted = admitted_profiles()
        .into_iter()
        .map(|profile| route_profile_name(&profile).to_string())
        .collect::<BTreeSet<_>>();
    profiles.retain(|profile| admitted.contains(profile));

    let explicit_conflict =
        explicit_binding_conflicts(&request.explicit, &profiles, &intents, &families);
    if explicit_conflict {
        return DeterministicRouteResult {
            resolution: DeterministicResolution::ContradictoryExplicitBinding,
            candidates: Vec::new(),
            observations,
            inventory_omitted: inventory.omitted,
            words_read,
        };
    }

    let mut candidates = TASK_FAMILY_CATALOG
        .iter()
        .filter(|entry| {
            (profiles.is_empty() || profiles.contains(entry.profile))
                && (intents.is_empty() || intents.contains(entry.intent.as_str()))
                && (families.is_empty() || families.contains(&entry.id))
                && admitted.contains(entry.profile)
        })
        .map(|entry| RouteCandidate {
            profile: ProfileId::parse(entry.profile),
            intent: entry.intent,
            family: entry.id,
            bases: observations.clone(),
            contract_ref: contract_ref(entry.profile, entry.intent),
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|left, right| {
        (
            route_profile_name(&left.profile),
            left.intent.as_str(),
            left.family,
        )
            .cmp(&(
                route_profile_name(&right.profile),
                right.intent.as_str(),
                right.family,
            ))
    });

    let resolution = match candidates.len() {
        0 => DeterministicResolution::Unknown,
        1 => DeterministicResolution::Unique,
        _ => DeterministicResolution::Ambiguous,
    };
    DeterministicRouteResult {
        resolution,
        candidates,
        observations,
        inventory_omitted: inventory.omitted,
        words_read,
    }
}

pub(super) fn contract_ref(profile: &str, intent: IntentId) -> &'static str {
    if intent != IntentId::Create {
        return intent_contract(intent.as_str())
            .expect("typed intent must have a contract")
            .contract_ref;
    }
    descriptor_for_name(profile)
        .and_then(|profile| profile.contract_ref)
        .unwrap_or_else(|| intent_contract("create").unwrap().contract_ref)
}

fn route_profile_name(profile: &ProfileId) -> &str {
    descriptor_for_name(profile.as_str())
        .map(|descriptor| descriptor.canonical)
        .unwrap_or_else(|| profile.as_str())
}

pub(super) fn canonical_profile_name(profile: &str) -> String {
    descriptor_for_name(profile)
        .map(|descriptor| descriptor.canonical.to_string())
        .unwrap_or_else(|| profile.to_string())
}

pub(super) fn has_profile_evidence(observations: &[RouteBasis]) -> bool {
    !profile_evidence_profiles(observations).is_empty()
}

pub(super) fn profile_evidence_profiles(observations: &[RouteBasis]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for basis in observations {
        match basis.rule {
            "explicit.profile"
            | "request.profile.snapshot"
            | "request.profile.cli"
            | "request.profile.nextjs"
            | "request.profile.data" => {
                out.insert(canonical_profile_name(&basis.observation));
            }
            "workspace.snapshots" => {
                out.insert(INGEST_PROFILE_ID.to_string());
            }
            "workspace.cli_main" => {
                out.insert(PYTHON_CLI_PROFILE_ID.to_string());
            }
            "workspace.nextjs_app_router" => {
                out.insert(NEXTJS_PROFILE_ID.to_string());
            }
            "workspace.tabular_pipeline" => {
                out.insert(DATA_PROFILE_ID.to_string());
            }
            _ => {}
        }
    }
    out
}

pub(super) fn has_intent_evidence(observations: &[RouteBasis]) -> bool {
    observations
        .iter()
        .any(|basis| basis.rule == "explicit.intent" || basis.rule.starts_with("request.intent."))
}

pub(super) fn settled_intent(observations: &[RouteBasis]) -> Option<IntentId> {
    let mut found = BTreeSet::new();
    for basis in observations {
        let value = if basis.rule == "explicit.intent" {
            basis.observation.as_str()
        } else if let Some(value) = basis.rule.strip_prefix("request.intent.") {
            value
        } else {
            continue;
        };
        if let Some(contract) = intent_contract(value) {
            found.insert(contract.id.as_str().to_string());
        }
    }
    if found.len() != 1 {
        return None;
    }
    match found.into_iter().next().as_deref() {
        Some("create") => Some(IntentId::Create),
        Some("fix") => Some(IntentId::Fix),
        Some("investigate") => Some(IntentId::Investigate),
        _ => None,
    }
}

pub(super) fn observed_families(observations: &[RouteBasis]) -> BTreeSet<TaskFamilyId> {
    let mut out = BTreeSet::new();
    for basis in observations {
        match basis.rule {
            "material.family.list" => {
                out.insert(TaskFamilyId::List);
            }
            "material.family.table" => {
                out.insert(TaskFamilyId::Table);
            }
            "explicit.family" | "request.family" => {
                let family = TaskFamilyId::parse(&basis.observation);
                if family != TaskFamilyId::Unknown {
                    out.insert(family);
                }
            }
            _ => {}
        }
    }
    out
}

fn explicit_binding_conflicts(
    explicit: &ExplicitRouteBinding,
    observed_profiles: &BTreeSet<String>,
    observed_intents: &BTreeSet<String>,
    observed_families: &BTreeSet<TaskFamilyId>,
) -> bool {
    let profile_conflict = explicit.profile.as_ref().is_some_and(|profile| {
        observed_profiles.len() > 1 && observed_profiles.contains(route_profile_name(profile))
    });
    let intent_conflict = explicit.intent.is_some_and(|intent| {
        observed_intents.len() > 1 && observed_intents.contains(intent.as_str())
    });
    let family_conflict = explicit
        .family
        .is_some_and(|family| observed_families.len() > 1 && observed_families.contains(&family));
    profile_conflict || intent_conflict || family_conflict
}

fn observe_workspace(
    paths: &[String],
    profiles: &mut BTreeSet<String>,
    observations: &mut Vec<RouteBasis>,
    words_read: &mut Vec<RouteWord>,
) {
    let has = |needle: &str| paths.iter().any(|path| path == needle);
    let prefix = |needle: &str| paths.iter().any(|path| path.starts_with(needle));
    if prefix("data/snapshots/") {
        profiles.insert(INGEST_PROFILE_ID.to_string());
        observations.push(RouteBasis {
            rule: "workspace.snapshots",
            observation: "data/snapshots/".to_string(),
        });
        words_read.push(RouteWord {
            word: "workspace.snapshots".to_string(),
            as_binding: format!("profile:{INGEST_PROFILE_ID}"),
        });
    }
    if has("cli/main.py") {
        profiles.insert(PYTHON_CLI_PROFILE_ID.to_string());
        observations.push(RouteBasis {
            rule: "workspace.cli_main",
            observation: "cli/main.py".to_string(),
        });
        words_read.push(RouteWord {
            word: "workspace.cli_main".to_string(),
            as_binding: format!("profile:{PYTHON_CLI_PROFILE_ID}"),
        });
    }
    if has("package.json") && (prefix("app/") || prefix("src/app/")) {
        profiles.insert(NEXTJS_PROFILE_ID.to_string());
        observations.push(RouteBasis {
            rule: "workspace.nextjs_app_router",
            observation: "package.json + App Router".to_string(),
        });
        words_read.push(RouteWord {
            word: "workspace.nextjs_app_router".to_string(),
            as_binding: format!("profile:{NEXTJS_PROFILE_ID}"),
        });
    }
    if has("pipeline/main.py")
        && paths
            .iter()
            .any(|path| path.ends_with(".csv") || path.ends_with(".tsv"))
    {
        profiles.insert(DATA_PROFILE_ID.to_string());
        observations.push(RouteBasis {
            rule: "workspace.tabular_pipeline",
            observation: "pipeline/main.py + tabular input".to_string(),
        });
        words_read.push(RouteWord {
            word: "workspace.tabular_pipeline".to_string(),
            as_binding: format!("profile:{DATA_PROFILE_ID}"),
        });
    }
}

fn observe_request(
    request: &str,
    infer_intent: bool,
    profiles: &mut BTreeSet<String>,
    intents: &mut BTreeSet<String>,
    observations: &mut Vec<RouteBasis>,
    words_read: &mut Vec<RouteWord>,
) {
    let lower = request.to_ascii_lowercase();
    let compact = lower.split_whitespace().collect::<String>();
    if infer_intent {
        insert_on_tokens(
            &compact,
            &["作成", "作って", "生成", "build", "create", "make"],
            "create",
            "request.intent.create",
            "intent",
            intents,
            observations,
            words_read,
        );
        insert_on_tokens(
            &compact,
            &["修正", "直して", "repair", "fix"],
            "fix",
            "request.intent.fix",
            "intent",
            intents,
            observations,
            words_read,
        );
        insert_on_tokens(
            &compact,
            &[
                "調査",
                "診断",
                "原因",
                "investigate",
                "diagnose",
                "reproduce",
            ],
            "investigate",
            "request.intent.investigate",
            "intent",
            intents,
            observations,
            words_read,
        );
    }
    insert_on_tokens(
        &compact,
        &["snapshot", "スナップショット", "htmlから", "イベント一覧"],
        INGEST_PROFILE_ID,
        "request.profile.ingest",
        "profile",
        profiles,
        observations,
        words_read,
    );
    insert_on_tokens(
        &compact,
        &["cli", "コマンドライン", "--help"],
        PYTHON_CLI_PROFILE_ID,
        "request.profile.cli",
        "profile",
        profiles,
        observations,
        words_read,
    );
    insert_on_tokens(
        &compact,
        &["next.js", "nextjs", "webアプリ", "クイズ", "ゲーム"],
        NEXTJS_PROFILE_ID,
        "request.profile.nextjs",
        "profile",
        profiles,
        observations,
        words_read,
    );
    insert_on_tokens(
        &compact,
        &["csv", "tsv", "集計", "移動平均", "前月比"],
        DATA_PROFILE_ID,
        "request.profile.data",
        "profile",
        profiles,
        observations,
        words_read,
    );
}

fn observe_families(
    request: &str,
    paths: &[String],
    families: &mut BTreeSet<TaskFamilyId>,
    observations: &mut Vec<RouteBasis>,
    words_read: &mut Vec<RouteWord>,
) {
    let lower = request.to_ascii_lowercase();
    let rules = [
        (TaskFamilyId::Quiz, &["quiz", "クイズ"][..]),
        (TaskFamilyId::Breakout, &["breakout", "ブロック崩し"][..]),
        (TaskFamilyId::Space, &["space", "invader", "インベーダ"][..]),
        (
            TaskFamilyId::Aggregation,
            &["月次×地域", "月次x地域", "地域別集計"][..],
        ),
        (TaskFamilyId::Timeseries, &["移動平均", "前月比"][..]),
        (
            TaskFamilyId::Stats,
            &["件数・合計・平均", "sum", "mean"][..],
        ),
        (
            TaskFamilyId::Filter,
            &["--pattern", "--count", "行を抽出"][..],
        ),
        (
            TaskFamilyId::CompileErrorFix,
            &["compile error", "build error", "コンパイル"][..],
        ),
        (
            TaskFamilyId::ContractHookFix,
            &["data-anvil", "contract hook", "restart hook"][..],
        ),
        (
            TaskFamilyId::Pipe,
            &[" pipe ", "pipe failure", "パイプ障害", "パイプ不具合"][..],
        ),
        (TaskFamilyId::Schema, &["schema", "スキーマ"][..]),
    ];
    for (family, tokens) in rules {
        let mut any = false;
        for token in tokens.iter().filter(|token| lower.contains(**token)) {
            any = true;
            words_read.push(RouteWord {
                word: (*token).to_string(),
                as_binding: format!("family:{}", family.as_str()),
            });
        }
        if any {
            families.insert(family);
            observations.push(RouteBasis {
                rule: "request.family",
                observation: family.to_string(),
            });
        }
    }
    if paths.iter().any(|path| {
        path.to_ascii_lowercase().contains("events-list")
            || path.to_ascii_lowercase().contains("list.html")
    }) || lower.contains("リスト構造")
        || lower.contains("一覧")
    {
        families.insert(TaskFamilyId::List);
        observations.push(RouteBasis {
            rule: "material.family.list",
            observation: "list-shaped snapshot".to_string(),
        });
        words_read.push(RouteWord {
            word: "list".to_string(),
            as_binding: "family:list".to_string(),
        });
    }
    if paths.iter().any(|path| {
        path.to_ascii_lowercase().contains("events-table")
            || path.to_ascii_lowercase().contains("table.html")
    }) || lower.contains("テーブル構造")
    {
        families.insert(TaskFamilyId::Table);
        observations.push(RouteBasis {
            rule: "material.family.table",
            observation: "table-shaped snapshot".to_string(),
        });
        words_read.push(RouteWord {
            word: "table".to_string(),
            as_binding: "family:table".to_string(),
        });
    }
}

fn insert_on_tokens(
    text: &str,
    tokens: &[&str],
    value: &str,
    rule: &'static str,
    as_kind: &str,
    output: &mut BTreeSet<String>,
    observations: &mut Vec<RouteBasis>,
    words_read: &mut Vec<RouteWord>,
) {
    let mut any = false;
    for token in tokens.iter().filter(|token| text.contains(**token)) {
        any = true;
        words_read.push(RouteWord {
            word: (*token).to_string(),
            as_binding: format!("{as_kind}:{value}"),
        });
    }
    if any {
        output.insert(value.to_string());
        observations.push(RouteBasis {
            rule,
            observation: value.to_string(),
        });
    }
}

#[derive(Debug)]
struct Inventory {
    paths: Vec<String>,
    omitted: usize,
}

fn bounded_inventory(root: &Path, excluded_top_level: &[&str]) -> Inventory {
    let mut pending = vec![(root.to_path_buf(), 0usize)];
    let mut paths = Vec::new();
    let mut omitted = 0;
    while let Some((directory, depth)) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        let mut entries = entries.flatten().collect::<Vec<_>>();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            let Ok(relative) = path.strip_prefix(root) else {
                continue;
            };
            let relative = normalize_relative(relative);
            if excluded_top_level
                .iter()
                .any(|excluded| relative.split('/').next() == Some(*excluded))
                || ignored_path(&relative)
                || entry.file_type().is_ok_and(|kind| kind.is_symlink())
            {
                continue;
            }
            if paths.len() >= MAX_INVENTORY_ENTRIES {
                omitted += 1;
                continue;
            }
            paths.push(relative);
            if depth < MAX_INVENTORY_DEPTH && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                pending.push((path, depth + 1));
            }
        }
    }
    paths.sort();
    Inventory { paths, omitted }
}

fn normalize_relative(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn ignored_path(path: &str) -> bool {
    path.split('/').any(|component| {
        matches!(
            component,
            ".git"
                | ".commandagent"
                | ".anvil"
                | "node_modules"
                | "target"
                | ".next"
                | "__pycache__"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::planner::profile::ProfileRuntimeRegistry;

    fn touch(root: &Path, relative: &str) {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "fixture").unwrap();
    }

    #[test]
    fn admitted_configuration_is_enumerated_from_runtime_admission_and_band_catalogs() {
        let profiles = admitted_profiles();
        for profile in [
            ProfileId::Nextjs,
            ProfileId::Data,
            ProfileId::PythonCli,
            ProfileId::Ingest,
        ] {
            assert!(profiles.contains(&profile));
            assert_eq!(
                ProfileRuntimeRegistry::resolve(&profile).profile_id(),
                profile
            );
        }
        assert!(
            TASK_FAMILY_CATALOG
                .iter()
                .all(|family| { value_for(family.profile, family.intent, family.id).is_some() })
        );
    }

    #[test]
    fn ingest_list_request_is_unique_only_with_rule_evidence() {
        let dir = tempfile::tempdir().unwrap();
        touch(dir.path(), "data/snapshots/events-list.html");
        let result = deterministic_route(RouteRequest {
            request: "HTMLのイベント一覧からレコードを作成してください",
            workspace: dir.path(),
            explicit: ExplicitRouteBinding::default(),
        });
        assert_eq!(result.resolution, DeterministicResolution::Unique);
        assert_eq!(result.candidates[0].profile, ProfileId::Ingest);
        assert_eq!(result.candidates[0].intent, IntentId::Create);
        assert_eq!(result.candidates[0].family, TaskFamilyId::List);
        assert!(!result.candidates[0].bases.is_empty());
        assert!(result.candidates[0].band().is_some());
    }

    #[test]
    fn false_deterministic_uniqueness_is_rejected_when_multiple_candidates_survive() {
        let dir = tempfile::tempdir().unwrap();
        touch(dir.path(), "data/snapshots/events-list.html");
        touch(dir.path(), "data/snapshots/events-table.html");
        let result = deterministic_route(RouteRequest {
            request: "HTMLスナップショットからイベントを作成してください",
            workspace: dir.path(),
            explicit: ExplicitRouteBinding::default(),
        });
        assert_eq!(result.resolution, DeterministicResolution::Ambiguous);
        assert_eq!(result.candidates.len(), 2);
        assert_eq!(
            result
                .candidates
                .iter()
                .map(|candidate| candidate.family)
                .collect::<BTreeSet<_>>(),
            BTreeSet::from([TaskFamilyId::List, TaskFamilyId::Table])
        );
    }

    #[test]
    fn japanese_pipeline_word_is_not_evidence_for_the_pipe_failure_family() {
        let dir = tempfile::tempdir().unwrap();
        touch(dir.path(), "data/snapshots/events-list.html");
        let result = deterministic_route(RouteRequest {
            request: "イベント一覧を整形するパイプラインを作成してください",
            workspace: dir.path(),
            explicit: ExplicitRouteBinding::default(),
        });
        assert_eq!(result.resolution, DeterministicResolution::Unique);
        assert_eq!(result.candidates[0].family, TaskFamilyId::List);
        assert!(
            result
                .observations
                .iter()
                .all(|basis| basis.observation != TaskFamilyId::Pipe.as_str())
        );
    }

    #[test]
    fn symlinks_and_dependency_trees_do_not_create_route_evidence() {
        let dir = tempfile::tempdir().unwrap();
        touch(
            dir.path(),
            "node_modules/pkg/data/snapshots/events-list.html",
        );
        let result = deterministic_route(RouteRequest {
            request: "作成してください",
            workspace: dir.path(),
            explicit: ExplicitRouteBinding::default(),
        });
        assert_ne!(result.resolution, DeterministicResolution::Unique);
        assert!(
            result
                .observations
                .iter()
                .all(|basis| basis.rule != "workspace.snapshots")
        );
    }

    #[test]
    fn explicit_binding_that_conflicts_with_observed_route_stops_for_human_correction() {
        let dir = tempfile::tempdir().unwrap();
        touch(dir.path(), "data/snapshots/events-list.html");
        let result = deterministic_route(RouteRequest {
            request: "CLIを作成してください",
            workspace: dir.path(),
            explicit: ExplicitRouteBinding {
                profile: Some(ProfileId::PythonCli),
                intent: Some(IntentId::Create),
                family: Some(TaskFamilyId::Stats),
            },
        });
        assert_eq!(
            result.resolution,
            DeterministicResolution::ContradictoryExplicitBinding
        );
        assert!(result.candidates.is_empty());
    }

    #[test]
    fn explicit_intent_is_not_reinferred_from_conflicting_request_words() {
        let dir = tempfile::tempdir().unwrap();
        let result = deterministic_route(RouteRequest {
            request: "Create a fix for the Next.js compile error",
            workspace: dir.path(),
            explicit: ExplicitRouteBinding {
                profile: Some(ProfileId::Nextjs),
                intent: Some(IntentId::Fix),
                family: None,
            },
        });

        assert_eq!(result.resolution, DeterministicResolution::Unique);
        assert_eq!(result.candidates[0].intent, IntentId::Fix);
        assert_eq!(result.candidates[0].family, TaskFamilyId::CompileErrorFix);
        assert!(
            result
                .observations
                .iter()
                .all(|basis| !basis.rule.starts_with("request.intent."))
        );
    }

    #[test]
    fn caller_owned_top_level_exclusion_omits_nested_route_evidence() {
        let dir = tempfile::tempdir().unwrap();
        touch(dir.path(), "sessions/first/data/snapshots/events-list.html");
        let request = || RouteRequest {
            request: "HTMLスナップショットからイベントのテーブル構造を作成してください",
            workspace: dir.path(),
            explicit: ExplicitRouteBinding {
                profile: Some(ProfileId::Ingest),
                ..ExplicitRouteBinding::default()
            },
        };

        let contaminated = deterministic_route(request());
        assert_eq!(contaminated.resolution, DeterministicResolution::Ambiguous);

        let isolated = deterministic_route_excluding_top_level(request(), &["sessions"]);
        assert_eq!(isolated.resolution, DeterministicResolution::Unique);
        assert_eq!(isolated.candidates[0].family, TaskFamilyId::Table);
        assert!(
            isolated
                .observations
                .iter()
                .all(|basis| basis.observation != TaskFamilyId::List.as_str())
        );
    }
}
