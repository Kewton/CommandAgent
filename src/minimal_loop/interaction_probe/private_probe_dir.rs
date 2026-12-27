use std::io;
use std::path::{Path, PathBuf};

use super::PlaywrightResolution;

fn verified_node_modules(root: &Path, resolution: &PlaywrightResolution) -> Option<PathBuf> {
    let target = super::probe_node_path_env(root, resolution)
        .into_iter()
        .find_map(|(name, value)| (name == "NODE_PATH").then(|| PathBuf::from(value)))?;
    Some(if target.is_absolute() {
        target
    } else {
        root.join(target)
    })
}

fn link_node_modules(
    private_dir: &Path,
    root: &Path,
    resolution: &PlaywrightResolution,
) -> io::Result<()> {
    let target = verified_node_modules(root, resolution).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "verified playwright node_modules is unavailable",
        )
    })?;
    if !target.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "verified playwright node_modules is unavailable",
        ));
    }
    let link = private_dir.join("node_modules");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, &link)?;
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(&target, &link)?;
    Ok(())
}

fn create_private_probe_dir_at(
    base: Option<&Path>,
    root: &Path,
    resolution: &PlaywrightResolution,
) -> io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("commandagent-interaction-probe-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let dir = match base {
        Some(base) => builder.tempdir_in(base)?,
        None => builder.tempdir()?,
    };
    link_node_modules(dir.path(), root, resolution)?;
    Ok(dir)
}

pub(super) fn create_private_probe_dir(
    root: &Path,
    resolution: &PlaywrightResolution,
) -> io::Result<tempfile::TempDir> {
    create_private_probe_dir_at(None, root, resolution)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_playwright(root: &Path, marker: &str) {
        let package = root.join("node_modules").join("playwright");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(
            package.join("package.json"),
            "{\"name\":\"playwright\",\"version\":\"0.0.0-test\",\"main\":\"index.js\"}\n",
        )
        .unwrap();
        std::fs::write(
            package.join("index.js"),
            format!("module.exports = {{ marker: {marker:?} }};\n"),
        )
        .unwrap();
    }

    fn resolution(root: &Path) -> PlaywrightResolution {
        let node_modules = root.join("node_modules");
        PlaywrightResolution {
            module_path: node_modules
                .join("playwright")
                .join("index.js")
                .display()
                .to_string(),
            module_dir: node_modules.join("playwright").display().to_string(),
            node_path: Some(node_modules.display().to_string()),
            location: "test".to_string(),
            version: "0.0.0-test".to_string(),
        }
    }

    #[test]
    #[cfg(unix)]
    fn private_probe_dir_is_owner_only_and_shadows_tmpdir_playwright() {
        if std::process::Command::new("node")
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_err()
        {
            return;
        }
        let outer = tempfile::tempdir().unwrap();
        write_playwright(outer.path(), "foreign");
        let verified = tempfile::tempdir().unwrap();
        write_playwright(verified.path(), "verified");
        let workspace = tempfile::tempdir().unwrap();
        let resolution = resolution(verified.path());
        let dir =
            create_private_probe_dir_at(Some(outer.path()), workspace.path(), &resolution).unwrap();
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        let link = dir.path().join("node_modules");
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            std::fs::read_link(&link).unwrap(),
            verified.path().join("node_modules")
        );
        let output = std::process::Command::new("node")
            .args(["-e", "console.log(require('playwright').marker)"])
            .current_dir(dir.path())
            .env_remove("NODE_PATH")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "verified");
    }

    #[test]
    fn private_probe_dir_fails_when_verified_node_modules_is_missing() {
        let workspace = tempfile::tempdir().unwrap();
        let missing = workspace.path().join("missing");
        let resolution = PlaywrightResolution {
            module_path: missing.join("playwright/index.js").display().to_string(),
            module_dir: missing.join("playwright").display().to_string(),
            node_path: Some(missing.display().to_string()),
            location: "test".to_string(),
            version: "0.0.0-test".to_string(),
        };
        let result = create_private_probe_dir_at(None, workspace.path(), &resolution);
        assert!(result.is_err());
    }
}
