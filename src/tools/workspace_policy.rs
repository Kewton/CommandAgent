use std::borrow::Cow;
use std::fmt;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, bail};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspacePolicy {
    Normal,
    NormalTask,
    ControllerMetadataAllowed,
    GeneratedArtifactsAllowed,
}

/// Issue #1325: a refusal of a path whose component is a generated-output name
/// (`target`, `node_modules`, `coverage`, `.next`, `__pycache__`, or `.cache`).
/// The text is the one the loop already classifies as `workspace_policy_blocked`;
/// the type exists so the loop can treat exactly this refusal as recoverable
/// without changing the recoverability of the other refusals that share the kind
/// string. `.git` deliberately does not use this type: its refusal stays fatal
/// as before (Issue #1325 acceptance 5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HiddenComponentAccess {
    pub component: String,
}

impl fmt::Display for HiddenComponentAccess {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "workspace_policy_blocked: path component `{}` is hidden from normal tasks",
            self.component
        )
    }
}

impl std::error::Error for HiddenComponentAccess {}

pub fn hidden_component_from_error(error: &anyhow::Error) -> Option<&HiddenComponentAccess> {
    error.downcast_ref::<HiddenComponentAccess>()
}

pub fn canonical_workspace_root(path: &Path) -> anyhow::Result<PathBuf> {
    path.canonicalize()
        .with_context(|| format!("failed to canonicalize workspace root {}", path.display()))
}

impl WorkspacePolicy {
    pub fn for_task_request() -> Self {
        Self::NormalTask
    }

    pub fn allows_component(self, component: &str) -> bool {
        match self {
            WorkspacePolicy::ControllerMetadataAllowed => component != ".git",
            WorkspacePolicy::GeneratedArtifactsAllowed => {
                !matches!(component, ".git" | ".commandagent" | ".anvil")
            }
            WorkspacePolicy::Normal | WorkspacePolicy::NormalTask => {
                !is_blocked_component(component)
            }
        }
    }
}

pub fn ensure_tool_path_allowed(
    root: &Path,
    path: &Path,
    policy: WorkspacePolicy,
) -> anyhow::Result<()> {
    // Credential blocking is independent of the metadata exception and of the
    // selected policy: `ControllerMetadataAllowed` does not admit secrets. Root
    // containment for walkers and leaves is enforced separately (via
    // `sensitive_skip`/canonical classification and the existing write guards),
    // so this gate stays a credential/component check only.
    if let Some(refusal) = super::sensitive_path::credential_refusal(root, path) {
        return Err(anyhow::Error::new(refusal));
    }
    let relative = workspace_relative(root, path);
    let rel = relative.as_deref().unwrap_or(path);
    let resolved = relative.is_some();
    let mut prefix = PathBuf::new();
    for component in rel.components() {
        let Component::Normal(part) = component else {
            continue;
        };
        // Issue #1325 review B3: push the component before the UTF-8 check, so
        // a non-UTF-8 component cannot shift the prefix of a later hidden name.
        // A non-UTF-8 component itself is never compared with a hidden name.
        prefix.push(part);
        let Some(name) = part.to_str() else {
            continue;
        };
        if policy.allows_component(name) {
            continue;
        }
        if super::hidden_path::is_engine_private_component(part) {
            return Err(super::hidden_path::path_error(root, path));
        }
        // Issue #1325 acceptance 5: `.git` metadata keeps its pre-existing
        // fatal refusal. The refusal text and `tool_error_kind` are pinned by
        // `tests/requirement_plan.rs` and the registry tests, so this stays a
        // plain error rather than the recoverable `HiddenComponentAccess`.
        if name == ".git" {
            bail!("workspace_policy_blocked: path component `{name}` is hidden from normal tasks");
        }
        // `__pycache__` and `.cache` are always hidden, but their refusal stays
        // recoverable. The other blocked names are visible only when the run's
        // start snapshot says Git tracks the path through the component (or,
        // when Git cannot answer, when the marker table does not hide it).
        // Issue #1325 review B1: a path that cannot be related to the workspace
        // root is fail-closed and never reaches the tracked or marker rule.
        if !resolved || !super::tracked_paths::component_is_visible(root, &prefix, name) {
            return Err(anyhow::Error::new(HiddenComponentAccess {
                component: name.to_string(),
            }));
        }
    }
    Ok(())
}

/// Issue #1325 review B1: relate `path` to `root` with one normalization.
///
/// A workspace root can be a symlinked path (`/var/...` on macOS) while a
/// resolved tool path is canonical. Comparing the raw root with the resolved
/// path loses the relative path, which made the marker rule read an absolute
/// parent (fail-open) and hid a tracked `src/target/`. The canonical fallbacks
/// cover an existing target and a new file created under the canonical root.
/// `None` means the path cannot be shown to be inside the workspace, and the
/// caller fails closed.
fn workspace_relative<'a>(root: &Path, path: &'a Path) -> Option<Cow<'a, Path>> {
    if let Ok(relative) = path.strip_prefix(root) {
        return Some(Cow::Borrowed(relative));
    }
    let canonical_root = root.canonicalize().ok()?;
    if let Ok(relative) = path.strip_prefix(&canonical_root) {
        return Some(Cow::Owned(relative.to_path_buf()));
    }
    let canonical_path = path.canonicalize().ok()?;
    canonical_path
        .strip_prefix(&canonical_root)
        .ok()
        .map(|relative| Cow::Owned(relative.to_path_buf()))
}

pub fn should_skip_path(root: &Path, path: &Path, policy: WorkspacePolicy) -> bool {
    ensure_tool_path_allowed(root, path, policy).is_err()
}

fn is_blocked_component(component: &str) -> bool {
    matches!(
        component,
        ".git"
            | ".commandagent"
            | ".anvil"
            | ".next"
            | "target"
            | "node_modules"
            | "coverage"
            | ".cache"
            | "__pycache__"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_workspace_policy_blocks_metadata_components() {
        let root = Path::new("/tmp/work");
        assert!(
            ensure_tool_path_allowed(
                root,
                Path::new("/tmp/work/.anvil/session.json"),
                WorkspacePolicy::NormalTask,
            )
            .is_err()
        );
        assert!(
            ensure_tool_path_allowed(
                root,
                Path::new("/tmp/work/my-node_modules-note.md"),
                WorkspacePolicy::NormalTask,
            )
            .is_ok()
        );
    }

    #[test]
    fn should_skip_path_follows_the_policy_decision() {
        // kills: workspace_policy.rs:65 should_skip_path -> true / false
        let root = Path::new("/tmp/work");
        for (path, policy, skipped) in [
            (
                "/tmp/work/.anvil/session.json",
                WorkspacePolicy::NormalTask,
                true,
            ),
            (
                "/tmp/work/node_modules/x/index.js",
                WorkspacePolicy::NormalTask,
                true,
            ),
            ("/tmp/work/src/main.rs", WorkspacePolicy::NormalTask, false),
            (
                "/tmp/work/.anvil/plan.yaml",
                WorkspacePolicy::ControllerMetadataAllowed,
                false,
            ),
            (
                "/tmp/work/.git/config",
                WorkspacePolicy::ControllerMetadataAllowed,
                true,
            ),
        ] {
            assert_eq!(
                should_skip_path(root, Path::new(path), policy),
                skipped,
                "{path} under {policy:?}"
            );
        }
    }

    #[test]
    fn controller_metadata_policy_allows_anvil_but_not_git() {
        let root = Path::new("/tmp/work");
        assert!(
            ensure_tool_path_allowed(
                root,
                Path::new("/tmp/work/.anvil/plan.yaml"),
                WorkspacePolicy::ControllerMetadataAllowed,
            )
            .is_ok()
        );
        assert!(
            ensure_tool_path_allowed(
                root,
                Path::new("/tmp/work/.git/config"),
                WorkspacePolicy::ControllerMetadataAllowed,
            )
            .is_err()
        );
    }

    #[test]
    fn blocked_component_refusal_keeps_the_pinned_text_and_type() {
        let root = Path::new("/tmp/work");
        let error = ensure_tool_path_allowed(
            root,
            Path::new("/tmp/work/node_modules/x/index.js"),
            WorkspacePolicy::NormalTask,
        )
        .unwrap_err();

        assert_eq!(
            error.to_string(),
            "workspace_policy_blocked: path component `node_modules` is hidden from normal tasks"
        );
        assert_eq!(
            hidden_component_from_error(&error),
            Some(&HiddenComponentAccess {
                component: "node_modules".to_string()
            })
        );
    }

    #[test]
    fn engine_private_refusal_keeps_its_own_type() {
        let root = Path::new("/tmp/work");
        let error = ensure_tool_path_allowed(
            root,
            Path::new("/tmp/work/.commandagent/state.json"),
            WorkspacePolicy::NormalTask,
        )
        .unwrap_err();

        assert!(super::super::hidden_path::access_from_error(&error).is_some());
        assert!(hidden_component_from_error(&error).is_none());
    }

    #[test]
    fn git_metadata_refusal_stays_fatal_with_the_pinned_text() {
        // Issue #1325 acceptance 5: `.git` metadata behaves exactly as before.
        let root = Path::new("/tmp/work");
        for path in ["/tmp/work/.git/config", "/tmp/work/.git/HEAD"] {
            let error =
                ensure_tool_path_allowed(root, Path::new(path), WorkspacePolicy::NormalTask)
                    .unwrap_err();

            assert_eq!(
                error.to_string(),
                "workspace_policy_blocked: path component `.git` is hidden from normal tasks",
                "{path}"
            );
            assert!(hidden_component_from_error(&error).is_none(), "{path}");
            assert_eq!(
                crate::tools::registry::tool_error_kind(&error),
                "workspace_policy_blocked",
                "{path}"
            );
            assert!(
                !crate::tools::registry::recoverable_tool_error(&error),
                "{path}"
            );
        }
    }

    #[test]
    fn cache_component_refusals_stay_recoverable() {
        let root = Path::new("/tmp/work");
        for path in [
            "/tmp/work/__pycache__/module.pyc",
            "/tmp/work/.cache/data.bin",
        ] {
            let error =
                ensure_tool_path_allowed(root, Path::new(path), WorkspacePolicy::NormalTask)
                    .unwrap_err();

            assert!(hidden_component_from_error(&error).is_some(), "{path}");
            assert_eq!(
                crate::tools::registry::tool_error_kind(&error),
                "workspace_policy_blocked",
                "{path}"
            );
            assert!(
                crate::tools::registry::recoverable_tool_error(&error),
                "{path}"
            );
        }
    }
}
