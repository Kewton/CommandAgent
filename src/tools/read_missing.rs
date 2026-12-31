//! Classify only an ordinary, policy-allowed missing Read target. This is an
//! error classification guard, not an atomic/openat replacement for Read.
use std::fs::Metadata;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use super::path_guard::{
    WorkspacePathNormalizationKind, strip_redundant_root_prefix, validate_workspace_relative,
};
use super::registry::ToolContext;
use super::workspace_policy::ensure_tool_path_allowed;

#[derive(Debug, thiserror::Error)]
#[error("read_path_missing: path does not exist: {relative}; no content was read")]
pub(crate) struct MissingRead {
    pub(crate) path: PathBuf,
    relative: String,
    #[source]
    source: anyhow::Error,
}

pub(crate) fn from_error(error: &anyhow::Error) -> Option<&MissingRead> {
    error.downcast_ref()
}

/// Issue #1656: the one shared missing-Read classification. An error is a
/// missing Read only when it carries one of the two typed errors, never when
/// its text happens to contain `read_path_missing`. Returns the path the loop
/// counts for repeated misses.
pub(crate) fn missing_read_path(error: &anyhow::Error) -> Option<&Path> {
    if let Some(missing) = from_error(error) {
        return Some(missing.path.as_path());
    }
    super::workspace_scope::paths::container_missing_read_from_error(error)
        .map(|missing| missing.path.as_path())
}

/// Capture before lookup so a failure after lookup can also be checked against
/// the original root/ancestors. A workspace-internal absolute path is admitted
/// as its lexical tail (Issue #1250); a salvable spelling, an outside path, or a
/// symlinked component retains the legacy error, so normalization never erases
/// evidence of a symlink for this allowance.
pub(crate) struct ReadFailureContext {
    proof: Option<Proof>,
}

struct Proof {
    requested_root: PathBuf,
    root: PathBuf,
    path: PathBuf,
    relative: String,
    ancestors: Vec<(PathBuf, Metadata)>,
}

impl ReadFailureContext {
    pub(crate) fn capture(context: &ToolContext, raw: &str) -> Self {
        Self {
            proof: Proof::capture(context, raw),
        }
    }

    pub(crate) fn classify_lookup(&self, error: anyhow::Error, normalized: &str) -> anyhow::Error {
        let Some(proof) = &self.proof else {
            return error;
        };
        let selected = proof
            .root
            .join(strip_redundant_root_prefix(&proof.root, normalized));
        self.classify(error, Some(&selected))
    }

    pub(crate) fn classify(&self, error: anyhow::Error, resolved: Option<&Path>) -> anyhow::Error {
        let Some(proof) = &self.proof else {
            return error;
        };
        // Preserve the existing workdir-prefix typo hint rather than suggesting
        // that the model create a second copy of an existing required file.
        if error.to_string().starts_with("path_not_found_recoverable:")
            || error
                .downcast_ref::<std::io::Error>()
                .is_none_or(|error| error.kind() != ErrorKind::NotFound)
            || resolved.is_some_and(|path| path != proof.path)
            || !proof.still_ordinary_missing()
        {
            return error;
        }
        MissingRead {
            path: proof.path.clone(),
            relative: proof.relative.clone(),
            source: error,
        }
        .into()
    }
}

impl Proof {
    fn capture(context: &ToolContext, raw: &str) -> Option<Self> {
        let root = context.root.canonicalize().ok()?;
        // The spelled workspace-relative paths whose components must all be
        // safe: the raw relative path, and for an absolute request both the
        // lexical tail *and* its redundant-root-stripped form. Every candidate
        // is checked below before any of them is adopted, so a same-named child
        // component cannot slip past the symlink/policy/protected guards.
        let mut candidates: Vec<PathBuf> = Vec::new();
        let spelled: PathBuf = if validate_workspace_relative(raw).is_ok() {
            // A salvable spelling is rewritten by the registry and keeps the
            // legacy (unclassified) error, so it is not an ordinary miss here.
            if super::path_guard::normalize_workspace_path(&context.root, raw)
                .ok()?
                .is_some()
            {
                return None;
            }
            workspace_relative(raw)?
        } else {
            // Issue #1250: a workspace-internal absolute path is admitted as its
            // lexical workspace-relative tail. Only `AbsoluteInsideWorkspace` is
            // taken; a salvaged spelling or an outside path stays unclassified.
            if !Path::new(raw).is_absolute() {
                return None;
            }
            lexical_relative_inside_root(&context.root, &root, raw)?
        };
        // The registry looks up `strip_redundant_root_prefix(spelled)` and may
        // adopt it, so the proof must use that form; but the pre-strip spelling
        // must pass the same guards first, or a same-named child that is a
        // symlink or a non-directory would never be inspected (Issue #1250 r2).
        let stripped = workspace_relative_from_prefix(&root, &spelled)?;
        if stripped != spelled {
            candidates.push(spelled);
        }
        candidates.push(stripped);
        if candidates
            .iter()
            .any(|candidate| candidate.as_os_str().is_empty())
        {
            return None;
        }
        let root_metadata = std::fs::symlink_metadata(&root).ok()?;
        if !root_metadata.is_dir() || root_metadata.file_type().is_symlink() {
            return None;
        }
        // The raw relative spelling keeps its legacy policy check; every
        // candidate (including the pre-strip tail of an absolute request) is
        // checked against the canonical root. Passing the absolute `raw` itself
        // would strip against a non-canonical `context.root` and inspect system
        // components above the workspace, so it is checked as `root.join(tail)`.
        if validate_workspace_relative(raw).is_ok() {
            ensure_tool_path_allowed(&root, &root.join(raw), context.workspace_policy).ok()?;
        }
        for candidate in &candidates {
            ensure_tool_path_allowed(&root, &root.join(candidate), context.workspace_policy)
                .ok()?;
            if crate::minimal_loop::protected_paths::matching_path(
                &root,
                &candidate.to_string_lossy(),
                &context.protected_paths,
            )
            .is_some()
            {
                return None;
            }
        }
        if crate::minimal_loop::protected_paths::matching_path(&root, raw, &context.protected_paths)
            .is_some()
        {
            return None;
        }
        let mut ancestors = vec![(root.clone(), root_metadata)];
        for candidate in &candidates {
            walk_ordinary_ancestors(&root, candidate, &mut ancestors)?;
        }
        // Adopt the stripped path (the one the registry looks up), keeping the
        // proof and the resolved lookup aligned.
        let relative = candidates.pop()?;
        let path = root.join(&relative);
        Some(Self {
            requested_root: context.root.clone(),
            root,
            path,
            relative: relative.to_str()?.to_string(),
            ancestors,
        })
    }

    fn still_ordinary_missing(&self) -> bool {
        if self.requested_root.canonicalize().ok().as_ref() != Some(&self.root) {
            return false;
        }
        for (path, before) in &self.ancestors {
            let Ok(after) = std::fs::symlink_metadata(path) else {
                return false;
            };
            if !after.is_dir() || after.file_type().is_symlink() || !same_directory(before, &after)
            {
                return false;
            }
        }
        let Ok(relative) = self.path.strip_prefix(&self.root) else {
            return false;
        };
        let mut current = self.root.clone();
        let mut components = relative.components().peekable();
        while let Some(component) = components.next() {
            current.push(component);
            match std::fs::symlink_metadata(&current) {
                Ok(metadata) => {
                    if metadata.file_type().is_symlink()
                        || (components.peek().is_some() && !metadata.is_dir())
                    {
                        return false;
                    }
                }
                Err(error) => return error.kind() == ErrorKind::NotFound,
            }
        }
        false
    }
}

/// Issue #1250: a workspace-relative spelling with its leading `.` components
/// dropped. Used for the raw relative request.
fn workspace_relative(raw: &str) -> Option<PathBuf> {
    let relative: PathBuf = Path::new(raw)
        .components()
        .filter(|component| !matches!(component, Component::CurDir))
        .collect();
    Some(relative)
}

/// Issue #1250: the redundant-root-stripped form of a workspace-relative tail,
/// matching the strip `resolve_existing_checked` applies at lookup time.
fn workspace_relative_from_prefix(root: &Path, tail: &Path) -> Option<PathBuf> {
    let stripped: PathBuf = strip_redundant_root_prefix(root, tail.to_str()?)
        .components()
        .filter(|component| !matches!(component, Component::CurDir))
        .collect();
    Some(stripped)
}

/// Walk the components of a workspace-relative candidate from the canonical
/// root. A symlink, a non-directory parent, or an error other than a missing
/// leaf refuses the classification; existing directory ancestors are recorded so
/// [`Proof::still_ordinary_missing`] can re-check them. A missing component ends
/// the walk (the leaf and everything below it may not exist yet).
fn walk_ordinary_ancestors(
    root: &Path,
    relative: &Path,
    ancestors: &mut Vec<(PathBuf, Metadata)>,
) -> Option<()> {
    let mut current = root.to_path_buf();
    let mut components = relative.components().peekable();
    while let Some(component) = components.next() {
        current.push(component);
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => return None,
            Ok(metadata) if components.peek().is_some() => {
                if !metadata.is_dir() {
                    return None;
                }
                if !ancestors.iter().any(|(path, _)| path == &current) {
                    ancestors.push((current.clone(), metadata));
                }
            }
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => break,
            Err(_) => return None,
        }
    }
    Some(())
}

/// Issue #1250: the workspace-relative tail of a workspace-internal absolute
/// path, taken lexically so a symlink component stays visible to the caller's
/// ancestor walk instead of being erased by `canonicalize`. Only an
/// `AbsoluteInsideWorkspace` normalization (no salvage) qualifies; the walk in
/// [`Proof::capture`] then refuses any symlinked component.
fn lexical_relative_inside_root(requested_root: &Path, root: &Path, raw: &str) -> Option<PathBuf> {
    let normalization = super::path_guard::normalize_workspace_path(requested_root, raw).ok()??;
    if normalization.kind != WorkspacePathNormalizationKind::AbsoluteInsideWorkspace {
        return None;
    }
    let raw_path = Path::new(raw);
    let tail = raw_path
        .strip_prefix(requested_root)
        .or_else(|_| raw_path.strip_prefix(root))
        .ok()?;
    let relative: PathBuf = tail
        .components()
        .filter(|component| !matches!(component, Component::CurDir))
        .collect();
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return None;
    }
    Some(relative)
}

#[cfg(unix)]
fn same_directory(before: &Metadata, after: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    before.dev() == after.dev() && before.ino() == after.ino()
}

#[cfg(not(unix))]
fn same_directory(_before: &Metadata, _after: &Metadata) -> bool {
    // Until a stable directory identity is available here, do not grant the
    // additional recoverability on this platform.
    false
}

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(super) mod test_hook;
