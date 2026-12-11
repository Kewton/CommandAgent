//! Issue #1332: a walker may enter or report a symlink only when the resolved
//! location is inside the workspace and visible to the workspace policy.
//!
//! `Grep` and `Glob` classify the lexical path they walk. A link whose own name
//! is ordinary has no hidden component, so `src/foo -> ../.git` was recursed
//! into and `src/cfg -> ../.git/config` was read even though the resolved target
//! is hidden. This leaf resolves the link and reuses
//! [`ensure_tool_path_allowed`] on the resolved path, so the walkers and the
//! direct read paths agree on what is hidden.
//!
//! The check is fail-closed: a link that cannot be inspected or resolved (a
//! broken link, a loop) and a target outside the canonical workspace root are
//! skipped. A non-symlink entry is never skipped here, so its behavior and the
//! extra syscalls stay with symlink entries.

use std::path::Path;

use super::workspace_policy::{WorkspacePolicy, ensure_tool_path_allowed};

/// True when `path` is a symlink that a walker must neither follow nor report.
///
/// The root and the resolved target are canonicalized before the comparison, so
/// a workspace root spelled through the macOS `/var` alias compares equal to the
/// resolved path. A non-symlink entry returns `false`; a caller may pass every
/// entry. A failing `lstat` and a failing `canonicalize` return `true`, so a
/// raced or unreadable entry is skipped rather than admitted.
pub(crate) fn resolved_hidden_skip(root: &Path, path: &Path, policy: WorkspacePolicy) -> bool {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(_) => return true,
    };
    if !metadata.file_type().is_symlink() {
        return false;
    }
    let Ok(canonical_root) = root.canonicalize() else {
        return true;
    };
    let Ok(resolved) = path.canonicalize() else {
        return true;
    };
    if !resolved.starts_with(&canonical_root) {
        return true;
    }
    ensure_tool_path_allowed(&canonical_root, &resolved, policy).is_err()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn root(dir: &tempfile::TempDir) -> std::path::PathBuf {
        dir.path().canonicalize().unwrap()
    }

    #[test]
    fn ordinary_entries_and_links_inside_the_workspace_are_not_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let root = root(&dir);
        std::fs::create_dir_all(root.join("lib")).unwrap();
        std::fs::write(root.join("lib/real.txt"), "ordinary\n").unwrap();
        std::fs::write(root.join("plain.txt"), "ordinary\n").unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::os::unix::fs::symlink("../lib", root.join("src/alias")).unwrap();
        std::os::unix::fs::symlink("../lib/real.txt", root.join("src/alias.txt")).unwrap();

        assert!(!resolved_hidden_skip(
            &root,
            &root.join("plain.txt"),
            WorkspacePolicy::NormalTask
        ));
        assert!(!resolved_hidden_skip(
            &root,
            &root.join("src/alias"),
            WorkspacePolicy::NormalTask
        ));
        assert!(!resolved_hidden_skip(
            &root,
            &root.join("src/alias.txt"),
            WorkspacePolicy::NormalTask
        ));
    }

    #[test]
    fn a_link_into_hidden_metadata_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let root = root(&dir);
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join(".git/config"), "secret\n").unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::os::unix::fs::symlink("../.git", root.join("src/foo")).unwrap();
        std::os::unix::fs::symlink("../.git/config", root.join("src/cfg")).unwrap();

        assert!(resolved_hidden_skip(
            &root,
            &root.join("src/foo"),
            WorkspacePolicy::NormalTask
        ));
        assert!(resolved_hidden_skip(
            &root,
            &root.join("src/cfg"),
            WorkspacePolicy::NormalTask
        ));
    }

    #[test]
    fn a_broken_link_and_an_outside_link_are_skipped() {
        let outside = tempfile::tempdir().unwrap();
        let outside_root = outside.path().canonicalize().unwrap();
        std::fs::write(outside_root.join("secret.txt"), "secret\n").unwrap();

        let dir = tempfile::tempdir().unwrap();
        let root = root(&dir);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::os::unix::fs::symlink("../missing", root.join("src/broken")).unwrap();
        std::os::unix::fs::symlink(&outside_root, root.join("src/out")).unwrap();
        std::os::unix::fs::symlink(outside_root.join("secret.txt"), root.join("src/out.txt"))
            .unwrap();

        for path in ["src/broken", "src/out", "src/out.txt"] {
            assert!(
                resolved_hidden_skip(&root, &root.join(path), WorkspacePolicy::NormalTask),
                "{path}"
            );
        }
    }
}
