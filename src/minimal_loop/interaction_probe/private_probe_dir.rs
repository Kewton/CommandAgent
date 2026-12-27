use std::io;
use std::path::Path;

use super::PlaywrightResolution;

fn write_shim(private_dir: &Path, resolution: &PlaywrightResolution) -> io::Result<()> {
    let package = private_dir.join("node_modules").join("playwright");
    std::fs::create_dir_all(&package)?;
    let module_path = Path::new(&resolution.module_path);
    let absolute = if module_path.is_absolute() {
        module_path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(module_path))
            .unwrap_or_else(|_| module_path.to_path_buf())
    };
    let quoted =
        serde_json::to_string(&absolute.to_string_lossy()).unwrap_or_else(|_| "\"\"".to_string());
    std::fs::write(
        package.join("index.js"),
        format!("module.exports = require({quoted});\n"),
    )
}

#[cfg(test)]
thread_local! {
    static TEST_BASE: std::cell::RefCell<Option<std::path::PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(super) fn with_test_base<R>(base: &Path, f: impl FnOnce() -> R) -> R {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_BASE.with(|cell| *cell.borrow_mut() = None);
        }
    }
    TEST_BASE.with(|cell| *cell.borrow_mut() = Some(base.to_path_buf()));
    let _reset = Reset;
    f()
}

fn create_private_probe_dir_at(
    base: Option<&Path>,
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
    write_shim(dir.path(), resolution)?;
    Ok(dir)
}

pub(super) fn create_private_probe_dir(
    resolution: &PlaywrightResolution,
) -> io::Result<tempfile::TempDir> {
    #[cfg(test)]
    let base = TEST_BASE.with(|cell| cell.borrow().clone());
    #[cfg(not(test))]
    let base: Option<std::path::PathBuf> = None;
    create_private_probe_dir_at(base.as_deref(), resolution)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::process::Command;

    fn node_available() -> bool {
        Command::new("node")
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .ok()
            .is_some_and(|status| status.success())
    }

    fn require_node() {
        assert!(
            node_available(),
            "node is required for the interaction probe private-dir tests; install node and ensure it is on PATH"
        );
    }

    fn write_playwright(node_modules: &Path, marker: &str) {
        let package = node_modules.join("playwright");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(
            package.join("package.json"),
            "{\"name\":\"playwright\",\"version\":\"0.0.0-test\",\"main\":\"index.js\"}\n",
        )
        .unwrap();
        std::fs::write(
            package.join("index.js"),
            format!("module.exports = {{ marker: {marker:?}, file: __filename }};\n"),
        )
        .unwrap();
    }

    fn resolution_for_module(module_path: &Path, node_path: Option<&Path>) -> PlaywrightResolution {
        PlaywrightResolution {
            module_path: module_path.display().to_string(),
            module_dir: module_path
                .parent()
                .map(|path| path.display().to_string())
                .unwrap_or_default(),
            node_path: node_path.map(|path| path.display().to_string()),
            location: "test".to_string(),
            version: "0.0.0-test".to_string(),
        }
    }

    fn require_marker(dir: &Path) -> std::process::Output {
        Command::new("node")
            .args(["-e", "console.log(require('playwright').marker)"])
            .current_dir(dir)
            .env_remove("NODE_PATH")
            .output()
            .unwrap()
    }

    #[test]
    #[cfg(unix)]
    fn private_probe_dir_is_owner_only_and_shadows_tmpdir_playwright() {
        require_node();
        let outer = tempfile::tempdir().unwrap();
        write_playwright(&outer.path().join("node_modules"), "foreign");
        let verified = tempfile::tempdir().unwrap();
        let verified_modules = verified.path().join("node_modules");
        write_playwright(&verified_modules, "verified");
        let resolution = resolution_for_module(
            &verified_modules.join("playwright/index.js"),
            Some(&verified_modules),
        );
        let dir = create_private_probe_dir_at(Some(outer.path()), &resolution).unwrap();
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        let shim = dir.path().join("node_modules/playwright/index.js");
        assert!(
            !std::fs::symlink_metadata(dir.path().join("node_modules"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(
            std::fs::read_to_string(&shim)
                .unwrap()
                .contains(&serde_json::to_string(&resolution.module_path).unwrap())
        );
        let output = require_marker(dir.path());
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "verified");
    }

    #[test]
    #[cfg(unix)]
    fn missing_resolution_module_does_not_fall_back_to_tmpdir_playwright() {
        require_node();
        let outer = tempfile::tempdir().unwrap();
        write_playwright(&outer.path().join("node_modules"), "foreign");
        let workspace = tempfile::tempdir().unwrap();
        let resolution =
            resolution_for_module(&workspace.path().join("missing/playwright/index.js"), None);
        let dir = create_private_probe_dir_at(Some(outer.path()), &resolution).unwrap();
        let output = require_marker(dir.path());
        assert!(!output.status.success(), "{output:?}");
        assert!(!String::from_utf8_lossy(&output.stdout).contains("foreign"));
    }

    #[test]
    #[cfg(unix)]
    fn linked_playwright_resolves_with_and_without_app_node_modules() {
        require_node();
        for app_has_node_modules in [false, true] {
            let outer = tempfile::tempdir().unwrap();
            write_playwright(&outer.path().join("node_modules"), "foreign");
            let verified = tempfile::tempdir().unwrap();
            let workspace = tempfile::tempdir().unwrap();
            let (module_path, verified_index) = if app_has_node_modules {
                let linked_modules = verified.path().join("linked-modules");
                let verified_index = linked_modules.join("playwright/index.js");
                let package = verified_index.parent().unwrap().to_path_buf();
                std::fs::create_dir_all(&package).unwrap();
                std::fs::write(
                    package.join("package.json"),
                    "{\"name\":\"playwright\",\"version\":\"0.0.0-test\",\"main\":\"index.js\"}\n",
                )
                .unwrap();
                std::fs::write(
                    &verified_index,
                    "module.exports = { marker: 'verified', file: __filename };\n",
                )
                .unwrap();
                let workspace_modules = workspace.path().join("node_modules");
                std::fs::create_dir_all(&workspace_modules).unwrap();
                std::os::unix::fs::symlink(&package, workspace_modules.join("playwright")).unwrap();
                (
                    workspace_modules.join("playwright/index.js"),
                    verified_index,
                )
            } else {
                let verified_modules = verified.path().join("node_modules");
                write_playwright(&verified_modules, "verified");
                let verified_index = verified_modules.join("playwright/index.js");
                (verified_index.clone(), verified_index)
            };
            assert!(!workspace.path().join("node_modules").exists() || app_has_node_modules);
            let resolution = resolution_for_module(&module_path, None);
            let dir = create_private_probe_dir_at(Some(outer.path()), &resolution).unwrap();
            let output = Command::new("node")
                .args(["-e", "process.stdout.write(require('playwright').file)"])
                .current_dir(dir.path())
                .env_remove("NODE_PATH")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{app_has_node_modules}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let resolved = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
            assert_eq!(
                std::fs::canonicalize(resolved).unwrap(),
                std::fs::canonicalize(verified_index).unwrap(),
                "{app_has_node_modules}"
            );
        }
    }

    #[test]
    #[cfg(unix)]
    fn shim_quotes_module_path_as_json_literal() {
        require_node();
        let outer = tempfile::tempdir().unwrap();
        write_playwright(&outer.path().join("node_modules"), "foreign");
        let weird = outer
            .path()
            .join("weird \"quote\" 日本語 space\nline }; throw new Error('pwned'); //");
        let module_path = weird.join("index.js");
        std::fs::create_dir_all(&weird).unwrap();
        std::fs::write(
            &module_path,
            "module.exports = { marker: 'quoted-path' };\n",
        )
        .unwrap();
        let resolution = resolution_for_module(&module_path, None);
        let dir = create_private_probe_dir_at(Some(outer.path()), &resolution).unwrap();
        let output = require_marker(dir.path());
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "quoted-path"
        );
    }

    fn snapshot_tree(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut entries = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                } else {
                    entries.push((path.clone(), std::fs::read(&path).unwrap()));
                }
            }
        }
        entries.sort();
        entries
    }

    #[test]
    #[cfg(unix)]
    fn probe_run_keeps_user_node_modules_and_removes_private_temp_dir() {
        let workspace = tempfile::tempdir().unwrap();
        let node_modules = workspace.path().join("node_modules");
        let nested = node_modules.join("playwright/nested/deep");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(
            node_modules.join("playwright/index.js"),
            "module.exports = {};\n",
        )
        .unwrap();
        std::fs::write(nested.join("file.txt"), "keep me\n").unwrap();
        let before = snapshot_tree(&node_modules);
        let outer = tempfile::tempdir().unwrap();
        let run_dir = workspace.path().join(".anvil/runs/test");
        std::fs::create_dir_all(&run_dir).unwrap();
        let fake_node = workspace.path().join("fake-node.sh");
        crate::exec_fixture::stage(
            &fake_node,
            Some(
                r#"#!/bin/sh
cat > "$3" <<'JSON'
{"ok":true,"status":"passed","interaction_success":true,"interaction_performed":true,"input_event_observed":true,"start_transition":true,"input_state_evaluated_after_start":true,"state_changed":true,"stage":"observing","steps":["surface_visible","start_transition","control_input_dispatched","input_state_evaluated_after_start","input_state_change"],"before_marker":"menu","after_marker":"running"}
JSON
exit 0
"#,
            ),
            "755",
        );
        super::super::write_test_availability_override(workspace.path(), true);
        super::super::write_test_node_program_override(workspace.path(), &fake_node);
        let evidence_path = run_dir.join("browser-interaction.json");
        let outcome = with_test_base(outer.path(), || {
            super::super::probe_browser_interaction_against_running_server(
                workspace.path(),
                34001,
                &run_dir,
                &evidence_path,
                std::time::Duration::from_secs(5),
            )
        });
        let observation = outcome.observation().expect("probe observation");
        assert!(observation.ok, "{observation:?}");
        let leftovers: Vec<_> = std::fs::read_dir(outer.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        assert_eq!(before, snapshot_tree(&node_modules));
    }
}
