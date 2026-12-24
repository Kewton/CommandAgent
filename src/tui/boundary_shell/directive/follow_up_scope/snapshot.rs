use std::collections::{BTreeMap, BTreeSet};
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::permission::FollowUpScope;
use crate::minimal_loop::loop_run::workspace_progress::{
    EXCLUDED_EXTENSIONS, GENERATED_COMPONENTS,
};
use crate::planner::side_effect_paths::UNAMBIGUOUS_SIDE_EFFECT_PATHS;

const BASELINE_SCHEMA_VERSION: u8 = 2;
const SNAPSHOT_HASH_BUFFER_BYTES: usize = 64 * 1024;
const GIT_TIMEOUT: Duration = Duration::from_secs(30);
const GIT_OUTPUT_CAP: usize = 8 * 1024 * 1024;
const HOST_MANAGED_STATE_DIRECTORIES: &[&str] = &[
    "boundary-confirmations",
    "boundary-directives",
    "boundary-directive-confirmations",
    "boundary-directive-runs",
    "boundary-sessions",
    "boundary-regression-freezes",
    "boundary-sheets",
    "boundary-recovery-run-confirmations",
    "boundary-follow-up-scopes",
    "boundary-follow-up-acceptance",
];
const HOST_MANAGED_WORKSPACE_DIRECTORIES: &[&str] = &[
    ".commandagent",
    ".anvil",
    ".commandagent-state",
    ".goal-verify-baseline",
    ".goal-verify-tools",
    ".git",
    ".commandagent-eval-home",
    ".commandagent-eval-tmp",
];

pub const FOLLOW_UP_SCOPES_DIR: &str = "boundary-follow-up-scopes";
pub const SENSITIVE_PATH_PLACEHOLDER: &str = "<redacted>";

pub(crate) fn relative_path_is_host_managed_target(relative: &str) -> bool {
    relative
        .split('/')
        .any(|component| HOST_MANAGED_WORKSPACE_DIRECTORIES.contains(&component))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotLimits {
    pub max_files: usize,
    pub max_total_bytes: u64,
}

impl Default for SnapshotLimits {
    fn default() -> Self {
        Self {
            max_files: 4096,
            max_total_bytes: 64 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RootIdentity {
    pub canonical_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dev: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ino: Option<u64>,
}

impl RootIdentity {
    pub fn capture(workspace: &Path) -> anyhow::Result<Self> {
        let canonical = workspace.canonicalize().map_err(|error| {
            anyhow::anyhow!(
                "inspection incomplete: work folder {} is unavailable: {error}",
                workspace.display()
            )
        })?;
        let metadata = std::fs::symlink_metadata(&canonical).map_err(|error| {
            anyhow::anyhow!(
                "inspection incomplete: work folder {} is unreadable: {error}",
                canonical.display()
            )
        })?;
        if !metadata.file_type().is_dir() {
            bail!("inspection incomplete: work folder is not a directory");
        }
        let (dev, ino) = root_device_identity(&metadata);
        Ok(Self {
            canonical_path: canonical.to_string_lossy().into_owned(),
            dev,
            ino,
        })
    }
}

#[cfg(unix)]
fn root_device_identity(metadata: &std::fs::Metadata) -> (Option<u64>, Option<u64>) {
    use std::os::unix::fs::MetadataExt;
    (Some(metadata.dev()), Some(metadata.ino()))
}

#[cfg(not(unix))]
fn root_device_identity(_metadata: &std::fs::Metadata) -> (Option<u64>, Option<u64>) {
    (None, None)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotEntry {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_ns: Option<u64>,
    #[serde(default, skip_serializing_if = "is_false", rename = "sensitive")]
    pub sensitive: bool,
}

impl SnapshotEntry {
    fn fingerprint(&self) -> String {
        if self.sensitive {
            return format!(
                "sensitive:{}:{}:{}",
                self.kind,
                self.bytes.unwrap_or(0),
                self.modified_ns.unwrap_or(0)
            );
        }
        match self.kind.as_str() {
            "link" => format!("link:{}", self.link_target.as_deref().unwrap_or("")),
            "file" => format!("file:{}", self.sha256.as_deref().unwrap_or("")),
            other => format!(
                "{other}:{}:{}",
                self.bytes.unwrap_or(0),
                self.modified_ns.unwrap_or(0)
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FollowUpBaseline {
    pub schema_version: u8,
    pub directive_hash: String,
    pub directive_round: u32,
    pub directive_target_run_id: String,
    pub scope: FollowUpScope,
    pub root: RootIdentity,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub host_managed_paths: Vec<String>,
    pub entries: BTreeMap<String, SnapshotEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded_locations: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FollowUpChangeKind {
    Added,
    Deleted,
    Modified,
    Moved,
    KindChanged,
    LinkTargetChanged,
}

impl FollowUpChangeKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Deleted => "deleted",
            Self::Modified => "modified",
            Self::Moved => "moved",
            Self::KindChanged => "kind_changed",
            Self::LinkTargetChanged => "link_target_changed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FollowUpChange {
    pub path: String,
    pub change: FollowUpChangeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_path: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FollowUpDiff {
    pub changed_files: Vec<String>,
    #[serde(default)]
    pub changed_file_count: usize,
    pub changes: Vec<FollowUpChange>,
    pub out_of_target_files: Vec<String>,
    #[serde(default)]
    pub out_of_target_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FollowUpComparison {
    pub diff: FollowUpDiff,
    pub excluded_locations: Vec<String>,
}

#[derive(Debug)]
pub struct CapturedWorkspace {
    pub root: PathBuf,
    pub entries: BTreeMap<String, SnapshotEntry>,
    pub excluded_locations: Vec<String>,
    pub diff: FollowUpDiff,
}

pub fn baseline_path(state_root: &Path, directive_hash: &str) -> anyhow::Result<PathBuf> {
    let suffix = super::super::directive_hash_suffix(directive_hash)?;
    Ok(state_root
        .join(FOLLOW_UP_SCOPES_DIR)
        .join(format!("{suffix}.json")))
}

pub fn state_root_from_directive_path(path: &Path) -> anyhow::Result<PathBuf> {
    path.parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .context("directive artifact has no boundary state root")
}

pub fn workspace_from_plan_path(plan_path: &Path) -> Option<PathBuf> {
    let plans = plan_path.parent()?;
    if plans.file_name()?.to_str()? != "plans" {
        return None;
    }
    let runtime = plans.parent()?;
    if runtime.file_name()?.to_str()? != crate::runtime_paths::WORKSPACE_DIR {
        return None;
    }
    runtime.parent().map(Path::to_path_buf)
}

pub fn capture_baseline(
    workspace: &Path,
    state_root: &Path,
    directive_hash: &str,
    directive_round: u32,
    directive_target_run_id: &str,
    scope: FollowUpScope,
    events_path: Option<&Path>,
) -> anyhow::Result<FollowUpBaseline> {
    capture_baseline_with_limits(
        workspace,
        state_root,
        directive_hash,
        directive_round,
        directive_target_run_id,
        scope,
        events_path,
        SnapshotLimits::default(),
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "capture identity is explicit at the sink"
)]
fn capture_baseline_with_limits(
    workspace: &Path,
    state_root: &Path,
    directive_hash: &str,
    directive_round: u32,
    directive_target_run_id: &str,
    scope: FollowUpScope,
    events_path: Option<&Path>,
    limits: SnapshotLimits,
) -> anyhow::Result<FollowUpBaseline> {
    let path = baseline_path(state_root, directive_hash)?;
    let root_identity = RootIdentity::capture(workspace)?;
    let root = PathBuf::from(&root_identity.canonical_path);
    let host_managed_paths = host_managed_paths_for(&root, state_root, events_path);
    let snapshot = snapshot_workspace(&root, &host_managed_paths, limits)?;
    if path.is_file() {
        let bytes = std::fs::read(&path)
            .with_context(|| format!("read follow-up baseline {}", path.display()))?;
        let existing: FollowUpBaseline = serde_json::from_slice(&bytes)
            .with_context(|| format!("parse follow-up baseline {}", path.display()))?;
        validate_baseline(&existing)?;
        if existing.directive_hash != directive_hash
            || existing.directive_round != directive_round
            || existing.directive_target_run_id != directive_target_run_id
            || existing.scope != scope
            || existing.root != root_identity
            || existing.host_managed_paths != host_managed_paths
            || existing.entries != snapshot.entries
        {
            bail!("follow-up baseline collision or stale baseline");
        }
        return Ok(existing);
    }
    let baseline = FollowUpBaseline {
        schema_version: BASELINE_SCHEMA_VERSION,
        directive_hash: directive_hash.to_string(),
        directive_round,
        directive_target_run_id: directive_target_run_id.to_string(),
        scope,
        root: root_identity,
        host_managed_paths,
        entries: snapshot.entries,
        excluded_locations: snapshot.excluded_locations,
    };
    validate_baseline(&baseline)?;
    write_immutable_json(&path, &baseline)?;
    Ok(baseline)
}

pub fn load_baseline(state_root: &Path, directive_hash: &str) -> anyhow::Result<FollowUpBaseline> {
    let path = baseline_path(state_root, directive_hash)?;
    let bytes = std::fs::read(&path)
        .with_context(|| format!("read follow-up baseline {}", path.display()))?;
    let baseline: FollowUpBaseline = serde_json::from_slice(&bytes)
        .with_context(|| format!("parse follow-up baseline {}", path.display()))?;
    validate_baseline(&baseline)?;
    if baseline.directive_hash != directive_hash {
        bail!("follow-up baseline does not match the confirmed directive");
    }
    Ok(baseline)
}

pub fn carry_baseline(
    workspace: &Path,
    state_root: &Path,
    previous: &FollowUpBaseline,
    directive_hash: &str,
    directive_round: u32,
    directive_target_run_id: &str,
    scope: FollowUpScope,
) -> anyhow::Result<FollowUpBaseline> {
    validate_baseline(previous)?;
    let current = RootIdentity::capture(workspace)?;
    if current != previous.root {
        bail!("inspection incomplete: continuing follow-up work folder moved or replaced");
    }
    let baseline = FollowUpBaseline {
        schema_version: BASELINE_SCHEMA_VERSION,
        directive_hash: directive_hash.to_string(),
        directive_round,
        directive_target_run_id: directive_target_run_id.to_string(),
        scope: previous.scope.union(&scope),
        root: previous.root.clone(),
        host_managed_paths: previous.host_managed_paths.clone(),
        entries: previous.entries.clone(),
        excluded_locations: previous.excluded_locations.clone(),
    };
    validate_baseline(&baseline)?;
    let path = baseline_path(state_root, directive_hash)?;
    if path.is_file() {
        let bytes = std::fs::read(&path)
            .with_context(|| format!("read follow-up baseline {}", path.display()))?;
        let existing: FollowUpBaseline = serde_json::from_slice(&bytes)
            .with_context(|| format!("parse follow-up baseline {}", path.display()))?;
        validate_baseline(&existing)?;
        if existing != baseline {
            bail!("follow-up baseline collision or stale baseline");
        }
        return Ok(existing);
    }
    write_immutable_json(&path, &baseline)?;
    Ok(baseline)
}

pub fn verify_workspace(
    workspace: &Path,
    baseline: &FollowUpBaseline,
    limits: SnapshotLimits,
) -> anyhow::Result<FollowUpComparison> {
    let captured = capture_against_baseline(workspace, baseline, limits)?;
    Ok(FollowUpComparison {
        diff: captured.diff,
        excluded_locations: captured.excluded_locations,
    })
}

pub fn capture_against_baseline(
    workspace: &Path,
    baseline: &FollowUpBaseline,
    limits: SnapshotLimits,
) -> anyhow::Result<CapturedWorkspace> {
    validate_baseline(baseline)?;
    let current = RootIdentity::capture(workspace)?;
    if current != baseline.root {
        bail!("inspection incomplete: work folder moved or replaced");
    }
    let root = PathBuf::from(&baseline.root.canonical_path);
    let snapshot = snapshot_workspace(&root, &baseline.host_managed_paths, limits)?;
    let diff = diff_snapshots(&baseline.entries, &snapshot.entries, &baseline.scope);
    Ok(CapturedWorkspace {
        root,
        entries: snapshot.entries,
        excluded_locations: snapshot.excluded_locations,
        diff,
    })
}

pub fn diff_snapshots(
    before: &BTreeMap<String, SnapshotEntry>,
    after: &BTreeMap<String, SnapshotEntry>,
    scope: &FollowUpScope,
) -> FollowUpDiff {
    let mut raw_changes = Vec::new();
    let mut removed = BTreeMap::<String, Vec<(String, bool)>>::new();
    let mut added = BTreeMap::<String, Vec<(String, bool)>>::new();
    for (path, entry) in before {
        match after.get(path) {
            Some(current) if current == entry => {}
            Some(current) => {
                let sensitive = entry.sensitive || current.sensitive;
                let change = if entry.kind != current.kind {
                    FollowUpChangeKind::KindChanged
                } else if sensitive {
                    FollowUpChangeKind::Modified
                } else if entry.kind == "link" && entry.link_target != current.link_target {
                    FollowUpChangeKind::LinkTargetChanged
                } else {
                    FollowUpChangeKind::Modified
                };
                raw_changes.push(RawChange {
                    path: path.clone(),
                    change,
                    previous_path: None,
                    sensitive,
                });
            }
            None => removed
                .entry(entry.fingerprint())
                .or_default()
                .push((path.clone(), entry.sensitive)),
        }
    }
    for (path, entry) in after {
        if !before.contains_key(path) {
            added
                .entry(entry.fingerprint())
                .or_default()
                .push((path.clone(), entry.sensitive));
        }
    }
    let mut paired = BTreeSet::new();
    for (fingerprint, old_entries) in &removed {
        let Some(new_entries) = added.get(fingerprint) else {
            continue;
        };
        if old_entries.len() == 1 && new_entries.len() == 1 {
            paired.insert(fingerprint.clone());
            let (old_path, old_sensitive) = &old_entries[0];
            let (new_path, new_sensitive) = &new_entries[0];
            raw_changes.push(RawChange {
                path: new_path.clone(),
                change: FollowUpChangeKind::Moved,
                previous_path: Some(old_path.clone()),
                sensitive: *old_sensitive || *new_sensitive,
            });
        }
    }
    for (fingerprint, entries) in removed {
        if paired.contains(&fingerprint) {
            continue;
        }
        for (path, sensitive) in entries {
            raw_changes.push(RawChange {
                path,
                change: FollowUpChangeKind::Deleted,
                previous_path: None,
                sensitive,
            });
        }
    }
    for (fingerprint, entries) in added {
        if paired.contains(&fingerprint) {
            continue;
        }
        for (path, sensitive) in entries {
            raw_changes.push(RawChange {
                path,
                change: FollowUpChangeKind::Added,
                previous_path: None,
                sensitive,
            });
        }
    }
    raw_changes.sort_by(|left, right| {
        left.path
            .cmp(&right.path)
            .then_with(|| left.previous_path.cmp(&right.previous_path))
    });
    let mut sensitive_paths = BTreeSet::new();
    for change in &raw_changes {
        if change.sensitive {
            sensitive_paths.insert(change.path.clone());
            if let Some(previous) = &change.previous_path {
                sensitive_paths.insert(previous.clone());
            }
        }
    }
    let sensitive_display = sensitive_paths
        .into_iter()
        .enumerate()
        .map(|(index, path)| (path, format!("{SENSITIVE_PATH_PLACEHOLDER}:{}", index + 1)))
        .collect::<BTreeMap<_, _>>();
    let render = |path: &str| {
        sensitive_display
            .get(path)
            .cloned()
            .unwrap_or_else(|| path.to_string())
    };
    let changes = raw_changes
        .iter()
        .map(|change| FollowUpChange {
            path: render(&change.path),
            change: change.change,
            previous_path: change.previous_path.as_deref().map(render),
        })
        .collect::<Vec<_>>();
    let mut raw_changed = BTreeSet::new();
    for change in &raw_changes {
        raw_changed.insert(change.path.clone());
        if let Some(previous) = &change.previous_path {
            raw_changed.insert(previous.clone());
        }
    }
    let changed_files = raw_changed
        .iter()
        .map(|path| render(path))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let raw_out_of_target = raw_changed
        .iter()
        .filter(|path| !scope.allows(path))
        .cloned()
        .collect::<Vec<_>>();
    let out_of_target_files = raw_out_of_target
        .iter()
        .map(|path| render(path))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    FollowUpDiff {
        changed_file_count: raw_changed.len(),
        changed_files,
        changes,
        out_of_target_count: raw_out_of_target.len(),
        out_of_target_files,
    }
}

struct RawChange {
    path: String,
    change: FollowUpChangeKind,
    previous_path: Option<String>,
    sensitive: bool,
}

pub fn out_of_target_message(diff: &FollowUpDiff) -> String {
    let marked = diff
        .changed_files
        .iter()
        .map(|path| {
            if diff.out_of_target_files.contains(path) {
                format!("{path} [out-of-target]")
            } else {
                path.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "follow-up changed files outside the confirmed targets: {}; files changed since follow-up start: {marked}",
        diff.out_of_target_files.join(", ")
    )
}

pub fn append_changed_files(base: &str, diff: &FollowUpDiff) -> String {
    if diff.changed_files.is_empty() {
        return base.to_string();
    }
    format!(
        "{base}; files changed since follow-up start: {}",
        diff.changed_files.join(", ")
    )
}

#[derive(Debug)]
pub struct WorkspaceSnapshot {
    pub entries: BTreeMap<String, SnapshotEntry>,
    pub excluded_locations: Vec<String>,
}

/// Issue #1561: the work-folder snapshot a marked follow-up run takes at its start,
/// excluding the same host-managed places as the host baseline (runtime state, git
/// metadata, the events file inside the work folder).
pub fn snapshot_workspace_for_follow_up_run(
    root: &Path,
    events_path: Option<&Path>,
    limits: SnapshotLimits,
) -> anyhow::Result<WorkspaceSnapshot> {
    let host_managed = host_managed_paths_for(root, root, events_path);
    snapshot_workspace(root, &host_managed, limits)
}

pub fn snapshot_workspace(
    root: &Path,
    host_managed_paths: &[String],
    limits: SnapshotLimits,
) -> anyhow::Result<WorkspaceSnapshot> {
    let tracked = load_tracked_files(root)?;
    let mut entries = BTreeMap::new();
    let mut excluded_locations = BTreeSet::new();
    let mut total_bytes = 0u64;
    let mut stack = vec![(root.to_path_buf(), String::new(), false)];
    while let Some((directory, prefix, ancestor_generated)) = stack.pop() {
        let mut children = std::fs::read_dir(&directory)
            .map_err(|error| {
                anyhow::anyhow!(
                    "inspection incomplete: read work folder directory {}: {error}",
                    display_directory(&prefix)
                )
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| {
                anyhow::anyhow!(
                    "inspection incomplete: read work folder directory {}: {error}",
                    display_directory(&prefix)
                )
            })?;
        children.sort_by_key(std::fs::DirEntry::file_name);
        for child in children {
            let name_os = child.file_name();
            let Some(name) = name_os.to_str() else {
                bail!(
                    "inspection incomplete: work folder entry under {} is not valid UTF-8",
                    display_directory(&prefix)
                );
            };
            let relative = if prefix.is_empty() {
                name.to_string()
            } else {
                format!("{prefix}/{name}")
            };
            let path = child.path();
            if ignored_by_host(&path, host_managed_paths) {
                continue;
            }
            let metadata = std::fs::symlink_metadata(&path).map_err(|error| {
                anyhow::anyhow!("inspection incomplete: inspect {relative}: {error}")
            })?;
            let file_type = metadata.file_type();
            let sensitive =
                crate::tools::sensitive_path::relative_path_rule(Path::new(&relative)).is_some();
            if file_type.is_dir() {
                if sensitive {
                    insert_entry(
                        &mut entries,
                        relative,
                        sensitive_entry(&metadata, "dir"),
                        limits,
                    )?;
                    continue;
                }
                let generated = generated_directory_excluded(&relative, name);
                let effective_generated = ancestor_generated || generated;
                if effective_generated && !tracked.has_descendant(&relative) {
                    excluded_locations.insert(relative);
                    continue;
                }
                stack.push((path, relative, effective_generated));
                continue;
            }
            let extension_excluded = name
                .rsplit_once('.')
                .is_some_and(|(_, extension)| EXCLUDED_EXTENSIONS.contains(&extension));
            let generated_hidden = ancestor_generated || extension_excluded;
            if generated_hidden && !tracked.contains(&relative) {
                excluded_locations.insert(relative);
                continue;
            }
            if sensitive {
                let kind = entry_kind(&file_type);
                insert_entry(
                    &mut entries,
                    relative,
                    sensitive_entry(&metadata, kind),
                    limits,
                )?;
                continue;
            }
            if file_type.is_symlink() {
                let target = std::fs::read_link(&path).map_err(|error| {
                    anyhow::anyhow!("inspection incomplete: read link {relative}: {error}")
                })?;
                let Some(target) = target.to_str() else {
                    bail!("inspection incomplete: link target at {relative} is not valid UTF-8");
                };
                insert_entry(
                    &mut entries,
                    relative,
                    SnapshotEntry {
                        kind: "link".to_string(),
                        sha256: None,
                        link_target: Some(target.to_string()),
                        bytes: None,
                        modified_ns: None,
                        sensitive: false,
                    },
                    limits,
                )?;
                continue;
            }
            if file_type.is_file() {
                total_bytes = total_bytes
                    .checked_add(metadata.len())
                    .context("follow-up snapshot total size overflowed")?;
                if total_bytes > limits.max_total_bytes {
                    bail!(
                        "inspection incomplete: follow-up snapshot exceeded the total size limit of {} bytes in the work folder",
                        limits.max_total_bytes
                    );
                }
                let sha256 = file_sha256(&path, &relative)?;
                insert_entry(
                    &mut entries,
                    relative,
                    SnapshotEntry {
                        kind: "file".to_string(),
                        sha256: Some(sha256),
                        link_target: None,
                        bytes: Some(metadata.len()),
                        modified_ns: None,
                        sensitive: false,
                    },
                    limits,
                )?;
                continue;
            }
            insert_entry(
                &mut entries,
                relative,
                SnapshotEntry {
                    kind: "special".to_string(),
                    sha256: None,
                    link_target: None,
                    bytes: Some(metadata.len()),
                    modified_ns: metadata_modified_ns(&metadata),
                    sensitive: false,
                },
                limits,
            )?;
        }
    }
    Ok(WorkspaceSnapshot {
        entries,
        excluded_locations: excluded_locations.into_iter().collect(),
    })
}

fn insert_entry(
    entries: &mut BTreeMap<String, SnapshotEntry>,
    relative: String,
    entry: SnapshotEntry,
    limits: SnapshotLimits,
) -> anyhow::Result<()> {
    if entries.len() >= limits.max_files {
        bail!(
            "inspection incomplete: follow-up snapshot exceeded the file count limit of {} in the work folder",
            limits.max_files
        );
    }
    entries.insert(relative, entry);
    Ok(())
}

fn sensitive_entry(metadata: &std::fs::Metadata, kind: &str) -> SnapshotEntry {
    SnapshotEntry {
        kind: kind.to_string(),
        sha256: None,
        link_target: None,
        bytes: Some(metadata.len()),
        modified_ns: metadata_modified_ns(metadata),
        sensitive: true,
    }
}

fn entry_kind(file_type: &std::fs::FileType) -> &'static str {
    if file_type.is_symlink() {
        "link"
    } else if file_type.is_file() {
        "file"
    } else {
        "special"
    }
}

fn metadata_modified_ns(metadata: &std::fs::Metadata) -> Option<u64> {
    metadata
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|duration| u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX))
}

fn display_directory(prefix: &str) -> String {
    if prefix.is_empty() {
        "<root>".to_string()
    } else {
        prefix.to_string()
    }
}

fn generated_directory_excluded(relative: &str, name: &str) -> bool {
    if matches!(name, "target" | "coverage") {
        return !relative.contains('/');
    }
    GENERATED_COMPONENTS.contains(&name) || UNAMBIGUOUS_SIDE_EFFECT_PATHS.contains(&name)
}

fn ignores_by_git_path(relative: &str) -> bool {
    relative.split('/').any(|component| component == ".git")
}

fn ignored_by_host(path: &Path, host_managed_paths: &[String]) -> bool {
    host_managed_paths.iter().any(|managed| {
        let managed = Path::new(managed);
        path == managed || path.starts_with(managed)
    })
}

fn host_managed_paths_for(
    root: &Path,
    state_root: &Path,
    events_path: Option<&Path>,
) -> Vec<String> {
    let mut paths = HOST_MANAGED_WORKSPACE_DIRECTORIES
        .iter()
        .map(|name| path_string(&root.join(name)))
        .collect::<Vec<_>>();
    let state = normalized_absolute(root, state_root);
    if state.as_path() == root {
        for name in HOST_MANAGED_STATE_DIRECTORIES {
            paths.push(path_string(&root.join(name)));
        }
    } else if state.starts_with(root) {
        paths.push(path_string(&state));
    }
    if let Some(events) = events_path {
        let events = normalized_absolute(root, events);
        if events.starts_with(root) && events.as_path() != root {
            paths.push(path_string(&events));
        }
    }
    paths.sort();
    paths.dedup();
    paths
}

fn normalized_absolute(root: &Path, path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    };
    if let Ok(canonical) = absolute.canonicalize() {
        return canonical;
    }
    normalize_lexically(&absolute)
}

fn normalize_lexically(path: &Path) -> PathBuf {
    let mut output = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                output.pop();
            }
            other => output.push(other.as_os_str()),
        }
    }
    output
}

fn path_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn validate_baseline(baseline: &FollowUpBaseline) -> anyhow::Result<()> {
    if baseline.schema_version != BASELINE_SCHEMA_VERSION {
        bail!("unsupported follow-up baseline schema version");
    }
    super::super::directive_hash_suffix(&baseline.directive_hash)?;
    if baseline.directive_round == 0 {
        bail!("follow-up baseline round must be positive");
    }
    if baseline.directive_target_run_id.trim().is_empty() {
        bail!("follow-up baseline target run ID must not be empty");
    }
    if baseline.root.canonical_path.trim().is_empty() {
        bail!("follow-up baseline work folder identity is incomplete");
    }
    Ok(())
}

#[derive(Debug)]
struct TrackedFiles(BTreeSet<String>);

impl TrackedFiles {
    fn contains(&self, relative: &str) -> bool {
        self.0.contains(relative)
    }

    fn has_descendant(&self, relative: &str) -> bool {
        let prefix = format!("{relative}/");
        self.0
            .range(prefix.clone()..)
            .next()
            .is_some_and(|path| path.starts_with(&prefix))
    }
}

fn load_tracked_files(root: &Path) -> anyhow::Result<TrackedFiles> {
    load_tracked_files_with(root, GIT_TIMEOUT, GIT_OUTPUT_CAP)
}

fn load_tracked_files_with(
    root: &Path,
    timeout: Duration,
    output_cap: usize,
) -> anyhow::Result<TrackedFiles> {
    let Some(top) = git_output(root, &["rev-parse", "--show-toplevel"], timeout, output_cap)?
    else {
        return Ok(TrackedFiles(BTreeSet::new()));
    };
    let top = PathBuf::from(top.trim());
    let top = top.canonicalize().unwrap_or(top);
    let root_path = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let prefix = match root_path.strip_prefix(&top) {
        Ok(prefix) => path_string(prefix),
        Err(_) => return Ok(TrackedFiles(BTreeSet::new())),
    };
    let mut command = Command::new("git");
    command.arg("-C").arg(&top).args(["ls-files", "-z", "--"]);
    if !prefix.is_empty() {
        command.arg(&prefix);
    } else {
        command.arg(".");
    }
    let Some(bytes) = run_git_bytes(&mut command, timeout, output_cap)? else {
        bail!("inspection incomplete: git ls-files failed for work folder");
    };
    let mut files = BTreeSet::new();
    for raw in bytes.split(|byte| *byte == 0) {
        if raw.is_empty() {
            continue;
        }
        let Ok(path) = std::str::from_utf8(raw) else {
            continue;
        };
        let relative = if prefix.is_empty() {
            path.to_string()
        } else if let Some(stripped) = path.strip_prefix(&format!("{prefix}/")) {
            stripped.to_string()
        } else {
            continue;
        };
        if ignores_by_git_path(&relative) {
            continue;
        }
        files.insert(relative.replace('\\', "/"));
    }
    Ok(TrackedFiles(files))
}

fn git_output(
    root: &Path,
    args: &[&str],
    timeout: Duration,
    output_cap: usize,
) -> anyhow::Result<Option<String>> {
    let mut command = Command::new("git");
    command.arg("-C").arg(root).args(args);
    let Some(bytes) = run_git_bytes(&mut command, timeout, output_cap)? else {
        return Ok(None);
    };
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

fn run_git_bytes(
    command: &mut Command,
    timeout: Duration,
    output_cap: usize,
) -> anyhow::Result<Option<Vec<u8>>> {
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let options = crate::bounded_process::BoundedProcessOptions {
        stream_limit_bytes: output_cap,
        ..Default::default()
    };
    let outcome = crate::bounded_process::run_with_timeout_and_options(
        command,
        timeout,
        || false,
        || false,
        options,
    )
    .map_err(|error| anyhow::anyhow!("inspection incomplete: git command failed: {error}"))?;
    if outcome.kind != crate::bounded_process::BoundedProcessOutcomeKind::Exited {
        bail!("inspection incomplete: git command did not exit within the time limit");
    }
    if outcome.stdout_dropped_bytes > 0 || outcome.stdout.len() > output_cap {
        bail!("inspection incomplete: git output exceeded the {output_cap}-byte cap");
    }
    if !outcome.status.is_some_and(|status| status.success()) {
        return Ok(None);
    }
    Ok(Some(outcome.stdout))
}

fn file_sha256(path: &Path, relative: &str) -> anyhow::Result<String> {
    let mut file = std::fs::File::open(path)
        .map_err(|error| anyhow::anyhow!("inspection incomplete: read {relative}: {error}"))?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; SNAPSHOT_HASH_BUFFER_BYTES];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| anyhow::anyhow!("inspection incomplete: read {relative}: {error}"))?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn write_immutable_json(path: &Path, value: &FollowUpBaseline) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("create follow-up baseline directory {}", parent.display()))?;
    }
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    if path.exists() {
        let existing = std::fs::read(path)
            .with_context(|| format!("read existing follow-up baseline {}", path.display()))?;
        if existing != bytes {
            bail!("follow-up baseline collision or stale baseline");
        }
        return Ok(());
    }
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .with_context(|| format!("create follow-up baseline {}", path.display()))?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    Ok(())
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file_entry(contents: &str) -> SnapshotEntry {
        SnapshotEntry {
            kind: "file".to_string(),
            sha256: Some(format!("{:x}", Sha256::digest(contents.as_bytes()))),
            link_target: None,
            bytes: Some(contents.len() as u64),
            modified_ns: None,
            sensitive: false,
        }
    }

    #[test]
    fn diff_reports_added_deleted_modified_moved_kind_and_link_target_changes() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::write(root.join("src/main.py"), "print('one')\n").unwrap();
        std::fs::write(root.join("src/old.py"), "print('same')\n").unwrap();
        std::fs::write(root.join("docs/guide.md"), "guide\n").unwrap();
        std::fs::write(root.join("kind.txt"), "plain\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("src/main.py", root.join("link")).unwrap();
        let limits = SnapshotLimits::default();
        let before = snapshot_workspace(root, &[], limits).unwrap().entries;

        std::fs::write(root.join("src/main.py"), "print('two')\n").unwrap();
        std::fs::write(root.join("src/new.py"), "new\n").unwrap();
        std::fs::remove_file(root.join("docs/guide.md")).unwrap();
        std::fs::rename(root.join("src/old.py"), root.join("src/moved.py")).unwrap();
        #[cfg(unix)]
        {
            std::fs::remove_file(root.join("kind.txt")).unwrap();
            std::os::unix::fs::symlink("src/main.py", root.join("kind.txt")).unwrap();
            std::fs::remove_file(root.join("link")).unwrap();
            std::os::unix::fs::symlink("src/moved.py", root.join("link")).unwrap();
        }
        #[cfg(not(unix))]
        {
            std::fs::write(root.join("kind.txt"), "plain two\n").unwrap();
        }
        let after = snapshot_workspace(root, &[], limits).unwrap().entries;
        let diff = diff_snapshots(&before, &after, &FollowUpScope::any_file());
        let changes = diff
            .changes
            .iter()
            .map(|change| {
                (
                    change.path.as_str(),
                    change.change,
                    change.previous_path.as_deref(),
                )
            })
            .collect::<Vec<_>>();
        assert!(changes.contains(&("src/main.py", FollowUpChangeKind::Modified, None)));
        assert!(changes.contains(&("src/new.py", FollowUpChangeKind::Added, None)));
        assert!(changes.contains(&("docs/guide.md", FollowUpChangeKind::Deleted, None)));
        assert!(changes.contains(&(
            "src/moved.py",
            FollowUpChangeKind::Moved,
            Some("src/old.py")
        )));
        #[cfg(unix)]
        {
            assert!(changes.contains(&("kind.txt", FollowUpChangeKind::KindChanged, None)));
            assert!(changes.contains(&("link", FollowUpChangeKind::LinkTargetChanged, None)));
        }
        assert!(diff.out_of_target_files.is_empty());
        assert_eq!(diff.changed_file_count, diff.changed_files.len());
    }

    #[test]
    fn generated_output_is_excluded_by_path_shape_but_gitignored_files_are_not() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        std::fs::write(root.join(".gitignore"), "ignored-only.txt\n").unwrap();
        std::fs::write(root.join("README.md"), "doc\n").unwrap();
        let limits = SnapshotLimits::default();
        let before = snapshot_workspace(root, &[], limits).unwrap().entries;

        std::fs::create_dir_all(root.join("src/__pycache__")).unwrap();
        std::fs::write(root.join("src/__pycache__/main.pyc"), "cache").unwrap();
        std::fs::create_dir_all(root.join(".pytest_cache")).unwrap();
        std::fs::write(root.join(".pytest_cache/state"), "cache").unwrap();
        std::fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        std::fs::write(root.join("node_modules/pkg/index.js"), "dep").unwrap();
        std::fs::create_dir_all(root.join("target")).unwrap();
        std::fs::write(root.join("target/out.txt"), "build").unwrap();
        std::fs::write(root.join("ignored-only.txt"), "created\n").unwrap();

        let snapshot = snapshot_workspace(root, &[], limits).unwrap();
        let diff = diff_snapshots(&before, &snapshot.entries, &FollowUpScope::any_file());
        assert_eq!(diff.changed_files, vec!["ignored-only.txt".to_string()]);
        assert_eq!(diff.changes[0].change, FollowUpChangeKind::Added);
        assert_eq!(
            snapshot.excluded_locations,
            vec![
                ".pytest_cache".to_string(),
                "node_modules".to_string(),
                "src/__pycache__".to_string(),
                "target".to_string(),
            ]
        );
    }

    #[test]
    fn ordinary_nested_host_like_names_are_not_hidden() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        std::fs::create_dir_all(root.join("src/boundary-sessions")).unwrap();
        std::fs::write(root.join("src/boundary-sessions/model.rs"), "model\n").unwrap();
        std::fs::create_dir_all(root.join("src/build")).unwrap();
        std::fs::write(root.join("src/build/kept.txt"), "kept\n").unwrap();
        std::fs::create_dir_all(root.join("build")).unwrap();
        std::fs::write(root.join("build/kept.txt"), "kept\n").unwrap();
        std::fs::create_dir_all(root.join("src/target")).unwrap();
        std::fs::write(root.join("src/target/kept.txt"), "kept\n").unwrap();
        std::fs::create_dir_all(root.join("target")).unwrap();
        std::fs::write(root.join("target/hidden.txt"), "hidden\n").unwrap();
        let snapshot = snapshot_workspace(root, &[], SnapshotLimits::default()).unwrap();
        assert!(
            snapshot
                .entries
                .contains_key("src/boundary-sessions/model.rs")
        );
        assert!(snapshot.entries.contains_key("src/build/kept.txt"));
        assert!(snapshot.entries.contains_key("build/kept.txt"));
        assert!(snapshot.entries.contains_key("src/target/kept.txt"));
        assert!(!snapshot.entries.contains_key("target/hidden.txt"));
        assert_eq!(snapshot.excluded_locations, vec!["target".to_string()]);
    }

    #[test]
    fn tracked_files_under_generated_names_stay_visible() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        std::fs::create_dir_all(root.join("src/__pycache__")).unwrap();
        std::fs::write(root.join("src/__pycache__/tracked.pyc"), "kept\n").unwrap();
        std::fs::write(root.join("src/__pycache__/hidden.pyc"), "hidden\n").unwrap();
        let mut git = Command::new("git");
        git.arg("-C")
            .arg(root)
            .args(["init", "--quiet"])
            .status()
            .unwrap();
        let mut add = Command::new("git");
        add.arg("-C")
            .arg(root)
            .args(["add", "src/__pycache__/tracked.pyc"])
            .status()
            .unwrap();
        let snapshot = snapshot_workspace(root, &[], SnapshotLimits::default()).unwrap();
        assert!(snapshot.entries.contains_key("src/__pycache__/tracked.pyc"));
        assert!(!snapshot.entries.contains_key("src/__pycache__/hidden.pyc"));
    }

    #[test]
    fn failed_ls_files_is_inspection_incomplete() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        std::fs::write(root.join("tracked.txt"), "tracked\n").unwrap();
        let mut init = Command::new("git");
        init.arg("-C").arg(root).args(["init", "--quiet"]);
        assert!(init.status().unwrap().success());
        let mut add = Command::new("git");
        add.arg("-C").arg(root).args(["add", "tracked.txt"]);
        assert!(add.status().unwrap().success());
        std::fs::write(root.join(".git/index"), "corrupt").unwrap();
        let error = snapshot_workspace(root, &[], SnapshotLimits::default()).unwrap_err();
        assert!(
            error.to_string().contains("inspection incomplete"),
            "{error}"
        );
    }

    #[test]
    fn git_output_over_cap_is_inspection_incomplete() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        std::fs::write(root.join("long-tracked-filename.txt"), "tracked\n").unwrap();
        let mut init = Command::new("git");
        init.arg("-C").arg(root).args(["init", "--quiet"]);
        assert!(init.status().unwrap().success());
        let mut add = Command::new("git");
        add.arg("-C")
            .arg(root)
            .args(["add", "long-tracked-filename.txt"]);
        assert!(add.status().unwrap().success());
        let error = load_tracked_files_with(root, Duration::from_secs(2), 8).unwrap_err();
        assert!(
            error.to_string().contains("inspection incomplete"),
            "{error}"
        );
    }

    #[test]
    fn sensitive_paths_are_compared_by_metadata_and_never_read() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        std::fs::write(root.join(".env"), "SECRET=one\n").unwrap();
        let before = snapshot_workspace(root, &[], SnapshotLimits::default())
            .unwrap()
            .entries;
        let entry = &before[".env"];
        assert!(entry.sensitive);
        assert!(entry.sha256.is_none());
        assert!(entry.link_target.is_none());
        std::thread::sleep(std::time::Duration::from_millis(2));
        std::fs::write(root.join(".env"), "SECRET=two-longer\n").unwrap();
        let after = snapshot_workspace(root, &[], SnapshotLimits::default())
            .unwrap()
            .entries;
        let diff = diff_snapshots(&before, &after, &FollowUpScope::any_file());
        assert_eq!(diff.changes.len(), 1);
        assert!(diff.changes[0].path.starts_with(SENSITIVE_PATH_PLACEHOLDER));
        assert!(!format!("{diff:?}").contains(".env"));
    }

    #[test]
    fn root_identity_and_non_utf8_names_are_inspection_incomplete() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        std::fs::write(root.join("README.md"), "doc\n").unwrap();
        let baseline = FollowUpBaseline {
            schema_version: BASELINE_SCHEMA_VERSION,
            directive_hash: format!("sha256:{}", "c".repeat(64)),
            directive_round: 1,
            directive_target_run_id: "run-001".to_string(),
            scope: FollowUpScope::any_file(),
            root: RootIdentity::capture(root).unwrap(),
            host_managed_paths: Vec::new(),
            entries: snapshot_workspace(root, &[], SnapshotLimits::default())
                .unwrap()
                .entries,
            excluded_locations: Vec::new(),
        };
        let moved = tempfile::tempdir().unwrap();
        let error =
            verify_workspace(moved.path(), &baseline, SnapshotLimits::default()).unwrap_err();
        assert!(
            error.to_string().contains("inspection incomplete"),
            "{error}"
        );

        #[cfg(unix)]
        {
            use std::ffi::OsString;
            use std::os::unix::ffi::OsStringExt;
            let weird = OsString::from_vec(vec![b'b', b'a', b'd', 0xff]);
            if std::fs::write(root.join(weird), "x\n").is_ok() {
                let error = snapshot_workspace(root, &[], SnapshotLimits::default()).unwrap_err();
                assert!(
                    error.to_string().contains("inspection incomplete"),
                    "{error}"
                );
            }
        }
    }

    #[test]
    fn snapshot_limits_stop_before_a_partial_snapshot_is_used() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        for index in 0..3 {
            std::fs::write(root.join(format!("file-{index}.txt")), "content\n").unwrap();
        }
        let too_many = SnapshotLimits {
            max_files: 2,
            max_total_bytes: 1024,
        };
        let error = snapshot_workspace(root, &[], too_many).unwrap_err();
        assert!(
            error.to_string().contains("file count limit of 2"),
            "{error}"
        );
        let too_large = SnapshotLimits {
            max_files: 10,
            max_total_bytes: 10,
        };
        let error = snapshot_workspace(root, &[], too_large).unwrap_err();
        assert!(
            error.to_string().contains("total size limit of 10 bytes"),
            "{error}"
        );
    }

    #[test]
    fn snapshot_does_not_follow_links_outside_the_work_folder() {
        let outer = tempfile::tempdir().unwrap();
        let outside = outer.path().join("outside.txt");
        std::fs::write(&outside, "outside\n").unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, root.join("outside-link")).unwrap();
            std::os::unix::fs::symlink(outer.path(), root.join("outside-dir")).unwrap();
        }
        let snapshot = snapshot_workspace(root, &[], SnapshotLimits::default()).unwrap();
        assert!(!snapshot.entries.contains_key("outside.txt"));
        #[cfg(unix)]
        {
            assert_eq!(snapshot.entries.len(), 2);
            assert_eq!(snapshot.entries["outside-link"].kind, "link");
            assert_eq!(snapshot.entries["outside-dir"].kind, "link");
        }
    }

    #[test]
    fn carry_baseline_keeps_the_previous_snapshot_and_unions_targets() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        std::fs::write(root.join("README.md"), "doc\n").unwrap();
        let state_root = root.join("state");
        let first = capture_baseline(
            root,
            &state_root,
            &format!("sha256:{}", "a".repeat(64)),
            1,
            "run-001",
            FollowUpScope::only_these_files(["README.md".to_string()]).unwrap(),
            None,
        )
        .unwrap();
        let carried = carry_baseline(
            root,
            &state_root,
            &first,
            &format!("sha256:{}", "b".repeat(64)),
            2,
            "run-001",
            FollowUpScope::only_these_files(["docs/guide.md".to_string()]).unwrap(),
        )
        .unwrap();
        assert_eq!(carried.entries, first.entries);
        assert_eq!(carried.root, first.root);
        assert_eq!(
            carried.scope,
            FollowUpScope::only_these_files(["README.md".to_string(), "docs/guide.md".to_string()])
                .unwrap()
        );
    }

    #[test]
    fn only_these_files_marks_out_of_target_changes() {
        let before = BTreeMap::from([
            ("README.md".to_string(), file_entry("doc")),
            ("src/greet/main.py".to_string(), file_entry("before")),
        ]);
        let after = BTreeMap::from([
            ("README.md".to_string(), file_entry("doc\nmore")),
            ("src/greet/main.py".to_string(), file_entry("after")),
        ]);
        let scope = FollowUpScope::only_these_files(["README.md".to_string()]).unwrap();
        let diff = diff_snapshots(&before, &after, &scope);
        assert_eq!(
            diff.out_of_target_files,
            vec!["src/greet/main.py".to_string()]
        );
        let message = out_of_target_message(&diff);
        assert!(
            message.contains("src/greet/main.py [out-of-target]"),
            "{message}"
        );
        assert!(message.contains("README.md"), "{message}");
    }
}
