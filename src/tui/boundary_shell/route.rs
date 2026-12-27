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

    let explicit_profile = request
        .explicit
        .profile
        .as_ref()
        .map(|profile| route_profile_name(profile).to_string());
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
    let workspace_profiles = profiles.clone();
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
    let workspace_profiles = workspace_profiles
        .into_iter()
        .filter(|profile| admitted.contains(profile))
        .collect::<BTreeSet<_>>();

    let workspace_conflict = explicit_profile.as_ref().is_some_and(|explicit| {
        admitted.contains(explicit)
            && workspace_profiles
                .iter()
                .any(|workspace_profile| workspace_profile != explicit)
    });
    let explicit_profile_conflict = workspace_conflict
        || explicit_profile.as_ref().is_some_and(|explicit| {
            admitted.contains(explicit) && !profiles.is_empty() && !profiles.contains(explicit)
        });
    let explicit_conflict = explicit_profile_conflict
        || explicit_binding_conflicts(&request.explicit, &intents, &families);
    if explicit_conflict {
        return DeterministicRouteResult {
            resolution: DeterministicResolution::ContradictoryExplicitBinding,
            candidates: Vec::new(),
            observations,
            inventory_omitted: inventory.omitted,
            words_read,
        };
    }
    if let Some(explicit) = &explicit_profile {
        if admitted.contains(explicit) {
            if profiles.is_empty() {
                profiles.insert(explicit.clone());
            } else if profiles.len() > 1 && profiles.contains(explicit) {
                profiles.clear();
                profiles.insert(explicit.clone());
            }
        }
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
    let mut explicit = None;
    let mut observed = BTreeSet::new();
    for basis in observations {
        match basis.rule {
            "explicit.profile" => {
                explicit = Some(canonical_profile_name(&basis.observation));
            }
            "request.profile.ingest"
            | "request.profile.snapshot"
            | "request.profile.cli"
            | "request.profile.nextjs"
            | "request.profile.data" => {
                observed.insert(canonical_profile_name(&basis.observation));
            }
            "workspace.snapshots" => {
                observed.insert(INGEST_PROFILE_ID.to_string());
            }
            "workspace.cli_main" => {
                observed.insert(PYTHON_CLI_PROFILE_ID.to_string());
            }
            "workspace.nextjs_app_router" => {
                observed.insert(NEXTJS_PROFILE_ID.to_string());
            }
            "workspace.tabular_pipeline" => {
                observed.insert(DATA_PROFILE_ID.to_string());
            }
            _ => {}
        }
    }
    if let Some(explicit) = explicit {
        if observed.is_empty() || observed.contains(&explicit) {
            return BTreeSet::from([explicit]);
        }
        observed.insert(explicit);
        return observed;
    }
    observed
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
    observed_intents: &BTreeSet<String>,
    observed_families: &BTreeSet<TaskFamilyId>,
) -> bool {
    let intent_conflict = explicit.intent.is_some_and(|intent| {
        observed_intents.len() > 1 && observed_intents.contains(intent.as_str())
    });
    let family_conflict = explicit
        .family
        .is_some_and(|family| observed_families.len() > 1 && observed_families.contains(&family));
    intent_conflict || family_conflict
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
        observe_intent_tokens(&compact, intents, observations, words_read);
    }
    observe_profile_tokens(&lower, profiles, observations, words_read);
}

fn observe_intent_tokens(
    text: &str,
    output: &mut BTreeSet<String>,
    observations: &mut Vec<RouteBasis>,
    words_read: &mut Vec<RouteWord>,
) {
    let mut sink = TokenEvidenceSink {
        output,
        observations,
        words_read,
    };
    insert_on_tokens(
        text,
        &["作成", "作って", "生成", "build", "create", "make"],
        "create",
        "request.intent.create",
        "intent",
        &mut sink,
    );
    insert_on_tokens(
        text,
        &["修正", "直して", "repair", "fix"],
        "fix",
        "request.intent.fix",
        "intent",
        &mut sink,
    );
    insert_on_tokens(
        text,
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
        &mut sink,
    );
}

const PROFILE_TOKEN_GROUPS: &[(&[&str], &str, &str)] = &[
    (
        &["snapshot", "スナップショット", "htmlから", "イベント一覧"],
        INGEST_PROFILE_ID,
        "request.profile.ingest",
    ),
    (
        &["cli", "コマンドライン", "--help"],
        PYTHON_CLI_PROFILE_ID,
        "request.profile.cli",
    ),
    (
        &["next.js", "nextjs", "webアプリ", "クイズ", "ゲーム"],
        NEXTJS_PROFILE_ID,
        "request.profile.nextjs",
    ),
    (
        &["csv", "tsv", "集計", "移動平均", "前月比"],
        DATA_PROFILE_ID,
        "request.profile.data",
    ),
];

fn observe_profile_tokens(
    text: &str,
    output: &mut BTreeSet<String>,
    observations: &mut Vec<RouteBasis>,
    words_read: &mut Vec<RouteWord>,
) {
    let mut sink = TokenEvidenceSink {
        output,
        observations,
        words_read,
    };
    for &(tokens, value, rule) in PROFILE_TOKEN_GROUPS {
        insert_on_profile_tokens(text, tokens, value, rule, "profile", &mut sink);
    }
}

/// Profile tokens actually matched in `request`, using the same matching rule and order as
/// `observe_request`. Used by the card note so it names words read, not rule names.
pub(super) fn request_profile_words(request: &str) -> Vec<String> {
    let lower = request.to_ascii_lowercase();
    let mut words = Vec::new();
    for &(tokens, _, _) in PROFILE_TOKEN_GROUPS {
        for token in tokens
            .iter()
            .filter(|token| profile_token_matches(&lower, token))
        {
            let word = (*token).to_string();
            if !words.contains(&word) {
                words.push(word);
            }
        }
    }
    words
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

/// One rule for profile words: match on lowercased original text, allow whitespace between
/// characters, and require a boundary only at an end that is an ASCII letter/digit (a following
/// plural `s` is allowed; digits after an ASCII end are allowed; Japanese ends need none).
fn profile_token_matches(text: &str, token: &str) -> bool {
    let token = token.to_ascii_lowercase();
    let chars = token.chars().collect::<Vec<_>>();
    if chars.is_empty() {
        return false;
    }
    let starts_alnum = chars[0].is_ascii_alphanumeric();
    let ends_alnum = chars[chars.len() - 1].is_ascii_alphanumeric();
    for (start, _) in text.char_indices() {
        let mut rest = &text[start..];
        let mut matched = true;
        for (index, &want) in chars.iter().enumerate() {
            if index > 0 {
                rest = rest.trim_start();
            }
            let Some(next) = rest.chars().next() else {
                matched = false;
                break;
            };
            if next != want {
                matched = false;
                break;
            }
            rest = &rest[next.len_utf8()..];
        }
        if !matched {
            continue;
        }
        if starts_alnum
            && text[..start]
                .chars()
                .next_back()
                .is_some_and(|prev| prev.is_ascii_alphanumeric())
        {
            continue;
        }
        if ends_alnum {
            let after = rest.strip_prefix('s').unwrap_or(rest);
            if after
                .chars()
                .next()
                .is_some_and(|next| next.is_ascii_alphabetic())
            {
                continue;
            }
        }
        return true;
    }
    false
}

struct TokenEvidenceSink<'a> {
    output: &'a mut BTreeSet<String>,
    observations: &'a mut Vec<RouteBasis>,
    words_read: &'a mut Vec<RouteWord>,
}

fn insert_on_profile_tokens(
    text: &str,
    tokens: &[&str],
    value: &str,
    rule: &'static str,
    as_kind: &str,
    sink: &mut TokenEvidenceSink<'_>,
) {
    let mut any = false;
    for token in tokens
        .iter()
        .filter(|token| profile_token_matches(text, token))
    {
        any = true;
        sink.words_read.push(RouteWord {
            word: (*token).to_string(),
            as_binding: format!("{as_kind}:{value}"),
        });
    }
    if any {
        sink.output.insert(value.to_string());
        sink.observations.push(RouteBasis {
            rule,
            observation: value.to_string(),
        });
    }
}

fn insert_on_tokens(
    text: &str,
    tokens: &[&str],
    value: &str,
    rule: &'static str,
    as_kind: &str,
    sink: &mut TokenEvidenceSink<'_>,
) {
    let mut any = false;
    for token in tokens.iter().filter(|token| text.contains(**token)) {
        any = true;
        sink.words_read.push(RouteWord {
            word: (*token).to_string(),
            as_binding: format!("{as_kind}:{value}"),
        });
    }
    if any {
        sink.output.insert(value.to_string());
        sink.observations.push(RouteBasis {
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

    fn route_observations(request: &str, workspace: &Path) -> DeterministicRouteResult {
        deterministic_route(RouteRequest {
            request,
            workspace,
            explicit: ExplicitRouteBinding::default(),
        })
    }

    #[test]
    fn r1_profile_words_keep_japanese_digits_and_mixed_forms() {
        let dir = tempfile::tempdir().unwrap();
        for (request, profile) in [
            ("2Dゲームを作って", "nextjs"),
            ("HTMLゲームを作って", "nextjs"),
            ("JSクイズアプリを作って", "nextjs"),
            ("Pythonコマンドラインツール", "python-cli"),
            ("KPI前月比を出して", "data"),
            ("PDFスナップショットから", "ingest"),
            (
                "HTMLスナップショットからイベントのテーブル構造を作成してください",
                "ingest",
            ),
        ] {
            let result = route_observations(request, dir.path());
            let profiles = profile_evidence_profiles(&result.observations);
            assert_eq!(
                profiles,
                BTreeSet::from([profile.to_string()]),
                "{request}: {:?}",
                result.observations
            );
        }
    }

    #[test]
    fn r1_word_boundary_accepts_spaced_plural_version_and_japanese_adjacent_forms() {
        let dir = tempfile::tempdir().unwrap();
        for (request, profile) in [
            ("CLIを実行", "python-cli"),
            ("Use CLIs here", "python-cli"),
            ("CLI化する", "python-cli"),
            ("Next.jsアプリを作る", "nextjs"),
            ("run cli.py", "python-cli"),
            ("run my-cli", "python-cli"),
            ("use argparse_cli", "python-cli"),
            ("run --help", "python-cli"),
            ("Build a Web アプリ", "nextjs"),
            ("Create a Next js app", "nextjs"),
            ("Make a page from HTML から data", "ingest"),
            ("Show 移動 平均 report", "data"),
            ("Build nextjs14 app", "nextjs"),
            ("Build Next.js15 app", "nextjs"),
            ("Use csv2json", "data"),
            ("Read csvs", "data"),
        ] {
            let result = route_observations(request, dir.path());
            let profiles = profile_evidence_profiles(&result.observations);
            assert!(
                profiles.contains(profile),
                "{request}: expected {profile}, got {profiles:?} ({:?})",
                result.observations
            );
        }
    }

    #[test]
    fn r1_profile_words_do_not_match_inside_other_ascii_words() {
        let dir = tempfile::tempdir().unwrap();
        for request in [
            "Create a click counter",
            "Create a music player",
            "Build a public page",
            "Show traffic stats",
            "Build a clinic app",
            "Create a client app",
            "Build a Vitamin C tracker",
            "use mycli",
        ] {
            let result = route_observations(request, dir.path());
            assert!(
                !has_profile_evidence(&result.observations),
                "{request}: {:?}",
                result.observations
            );
        }
    }

    #[test]
    fn r1_family_words_stay_out_of_scope_and_unmatched_profile_requests_are_not_refused() {
        let dir = tempfile::tempdir().unwrap();
        let summary = route_observations("Create a summary", dir.path());
        assert!(observed_families(&summary.observations).contains(&TaskFamilyId::Stats));
        let library_only = route_observations(
            "Add the click dependency and the console script entry",
            dir.path(),
        );
        assert!(!has_profile_evidence(&library_only.observations));
        let resolved = super::super::gate_one_route::resolve_gate_one_route(
            &library_only,
            None,
            None,
            super::super::gate_one_route::GateOneSurface::Repl,
        );
        assert!(
            !matches!(
                resolved,
                super::super::gate_one_route::GateOneRouteResolution::Refused(_)
            ),
            "{resolved:?}"
        );
    }
}
