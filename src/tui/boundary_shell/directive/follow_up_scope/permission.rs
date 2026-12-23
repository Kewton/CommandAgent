use std::path::Path;

use anyhow::bail;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FollowUpPermission {
    OnlyTheseFiles,
    AnyFile,
}

impl FollowUpPermission {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::OnlyTheseFiles => "only_these_files",
            Self::AnyFile => "any_file",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "only_these_files" => Some(Self::OnlyTheseFiles),
            "any_file" => Some(Self::AnyFile),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FollowUpScope {
    pub permission: FollowUpPermission,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<String>,
}

impl FollowUpScope {
    pub fn any_file() -> Self {
        Self {
            permission: FollowUpPermission::AnyFile,
            targets: Vec::new(),
        }
    }

    pub fn only_these_files(targets: impl IntoIterator<Item = String>) -> anyhow::Result<Self> {
        let mut normalized = std::collections::BTreeSet::new();
        for raw in targets {
            normalized.insert(normalize_target(&raw)?);
        }
        if normalized.is_empty() {
            bail!("only-these-files permission requires at least one target file");
        }
        Ok(Self {
            permission: FollowUpPermission::OnlyTheseFiles,
            targets: normalized.into_iter().collect(),
        })
    }

    pub fn allows(&self, path: &str) -> bool {
        match self.permission {
            FollowUpPermission::AnyFile => true,
            FollowUpPermission::OnlyTheseFiles => self.targets.iter().any(|target| target == path),
        }
    }

    pub fn union(&self, other: &Self) -> Self {
        match (&self.permission, &other.permission) {
            (FollowUpPermission::OnlyTheseFiles, FollowUpPermission::OnlyTheseFiles) => {
                let targets = self
                    .targets
                    .iter()
                    .cloned()
                    .chain(other.targets.iter().cloned())
                    .collect::<std::collections::BTreeSet<_>>()
                    .into_iter()
                    .collect::<Vec<_>>();
                Self {
                    permission: FollowUpPermission::OnlyTheseFiles,
                    targets,
                }
            }
            _ => Self::any_file(),
        }
    }

    fn prompt_targets(&self) -> String {
        if self.targets.is_empty() {
            "(none)".to_string()
        } else {
            self.targets.join(", ")
        }
    }

    pub fn phase_guidance(&self) -> String {
        let permission = match self.permission {
            FollowUpPermission::OnlyTheseFiles => {
                "only these files may change (the confirmed targets below)".to_string()
            }
            FollowUpPermission::AnyFile => "any file in the work folder may change".to_string(),
        };
        format!(
            "Follow-up permission: {permission}.\nFollow-up targets: {}.",
            self.prompt_targets()
        )
    }
}

fn normalize_target(raw: &str) -> anyhow::Result<String> {
    let normalized = raw.trim().replace('\\', "/");
    let normalized = normalized.strip_prefix("./").unwrap_or(&normalized);
    crate::tools::path_guard::validate_workspace_relative(normalized)?;
    let parts = normalized
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect::<Vec<_>>();
    if parts.is_empty() {
        bail!("target path is empty");
    }
    Ok(parts.join("/"))
}

pub fn validate_target_path(workspace: &Path, raw: &str) -> anyhow::Result<String> {
    if raw.is_empty() || raw.trim() != raw {
        bail!("follow-up target path is not allowed");
    }
    if raw.contains(['*', '?', '[', ']', '{', '}']) {
        bail!("follow-up target may not contain wildcards");
    }
    if raw.ends_with('/') {
        bail!("follow-up target may not be a folder");
    }
    let normalized = normalize_target(raw)
        .map_err(|_| anyhow::anyhow!("follow-up target path is not allowed"))?;
    if normalized != raw {
        bail!("follow-up target path is not normalized");
    }
    if forbidden_target_relative(&normalized) {
        bail!("follow-up target path is sensitive");
    }
    let root = workspace
        .canonicalize()
        .map_err(|_| anyhow::anyhow!("follow-up target path is not allowed"))?;
    let candidate = workspace.join(&normalized);
    match std::fs::symlink_metadata(&candidate) {
        Ok(metadata) => {
            if metadata.file_type().is_dir() {
                bail!("follow-up target may not be a folder");
            }
            if !metadata.file_type().is_file() && !metadata.file_type().is_symlink() {
                bail!("follow-up target path is not allowed");
            }
            let resolved = crate::tools::path_guard::resolve_existing(workspace, &normalized)
                .map_err(|_| anyhow::anyhow!("follow-up target path is not allowed"))?;
            let relative = resolved
                .strip_prefix(&root)
                .map_err(|_| anyhow::anyhow!("follow-up target path is not allowed"))?
                .to_string_lossy()
                .replace('\\', "/");
            if forbidden_target_relative(&relative) {
                bail!("follow-up target path is sensitive");
            }
            let resolved_metadata = std::fs::metadata(&resolved)
                .map_err(|_| anyhow::anyhow!("follow-up target path is not allowed"))?;
            if resolved_metadata.is_dir() {
                bail!("follow-up target may not be a folder");
            }
            if !resolved_metadata.is_file() {
                bail!("follow-up target path is not allowed");
            }
            Ok(normalized)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            crate::tools::path_guard::resolve_for_create(workspace, &normalized)
                .map_err(|_| anyhow::anyhow!("follow-up target path is not allowed"))?;
            let mut ancestor = candidate.as_path();
            while let Some(parent) = ancestor.parent() {
                if std::fs::symlink_metadata(parent).is_ok() {
                    let canonical_parent = parent
                        .canonicalize()
                        .map_err(|_| anyhow::anyhow!("follow-up target path is not allowed"))?;
                    let relative = canonical_parent
                        .strip_prefix(&root)
                        .map_err(|_| anyhow::anyhow!("follow-up target path is not allowed"))?
                        .to_string_lossy()
                        .replace('\\', "/");
                    if forbidden_target_relative(&relative) {
                        bail!("follow-up target path is sensitive");
                    }
                    break;
                }
                ancestor = parent;
            }
            Ok(normalized)
        }
        Err(_) => bail!("follow-up target path is not allowed"),
    }
}

pub fn suggested_existing_targets(workspace: &Path, directive: &str) -> Vec<String> {
    let mut seen = std::collections::BTreeSet::new();
    let mut targets = Vec::new();
    for token in directive.split_whitespace() {
        let token = token.trim_matches(|character: char| {
            matches!(
                character,
                '`' | '"'
                    | '\''
                    | '('
                    | ')'
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | '<'
                    | '>'
                    | ','
                    | '.'
                    | ';'
                    | ':'
                    | '!'
                    | '?'
                    | '、'
                    | '。'
                    | '「'
                    | '」'
                    | '『'
                    | '』'
            )
        });
        if token.is_empty() {
            continue;
        }
        let Ok(normalized) = validate_target_path(workspace, token) else {
            continue;
        };
        let candidate = workspace.join(&normalized);
        if !candidate.is_file() {
            continue;
        }
        if seen.insert(normalized.clone()) {
            targets.push(normalized);
        }
    }
    targets
}

fn forbidden_target_relative(relative: &str) -> bool {
    crate::tools::sensitive_path::relative_path_is_sensitive(Path::new(relative))
        || super::snapshot::relative_path_is_host_managed_target(relative)
}
