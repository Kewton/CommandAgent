use std::path::{Component, Path, PathBuf};

pub(crate) fn make_entrypoint_executable(root: &Path, relative: &str) -> anyhow::Result<bool> {
    let Some(path) = eligible_entrypoint(root, relative) else {
        return Ok(false);
    };
    set_executable(root, &path)
}

/// Only a regular, readable file reached through ordinary components under
/// `root` is eligible. The workspace root itself is not inspected because it
/// may be a symlink (for example `/tmp` on macOS).
fn eligible_entrypoint(root: &Path, relative: &str) -> Option<PathBuf> {
    let relative_path = Path::new(relative);
    if relative_path.is_absolute() {
        return None;
    }
    let mut components = relative_path.components().peekable();
    components.peek()?;
    let mut path = root.to_path_buf();
    while let Some(component) = components.next() {
        let Component::Normal(part) = component else {
            return None;
        };
        path.push(part);
        let metadata = std::fs::symlink_metadata(&path).ok()?;
        if metadata.file_type().is_symlink() {
            return None;
        }
        if components.peek().is_none() {
            if !metadata.file_type().is_file() || !readable(&metadata, &path) {
                return None;
            }
        } else if !metadata.file_type().is_dir() {
            return None;
        }
    }
    Some(path)
}

#[cfg(unix)]
fn readable(metadata: &std::fs::Metadata, path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o444 != 0 && std::fs::File::open(path).is_ok()
}

#[cfg(not(unix))]
fn readable(_metadata: &std::fs::Metadata, path: &Path) -> bool {
    std::fs::File::open(path).is_ok()
}

fn set_executable(root: &Path, path: &Path) -> anyhow::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let metadata = std::fs::symlink_metadata(path)?;
        if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
            return Ok(false);
        }
        let mut permissions = metadata.permissions();
        let mode = permissions.mode();
        if mode & 0o111 != 0 {
            return Ok(false);
        }
        permissions.set_mode(mode | 0o755);
        crate::tools::host_write::set_permissions(root, path, permissions, "entrypoint_chmod")
    }
    #[cfg(not(unix))]
    {
        let _ = (root, path);
        Ok(false)
    }
}
