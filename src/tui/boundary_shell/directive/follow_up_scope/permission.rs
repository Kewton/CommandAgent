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
