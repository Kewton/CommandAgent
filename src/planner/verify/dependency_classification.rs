use std::path::Path;

use crate::minimal_loop::build_verifier;
use crate::tools::path_guard::resolve_existing;

use super::shell_words_with_spans;

pub(super) fn is_dependency_missing_for_command(root: &Path, command: &str, output: &str) -> bool {
    if is_existing_workspace_python_script(root, command)
        || build_verifier::output_reports_workspace_internal_missing(root, output)
    {
        return false;
    }
    build_verifier::is_dependency_missing_output(output)
}

fn is_existing_workspace_python_script(root: &Path, command: &str) -> bool {
    let Some(words) = shell_words_with_spans(command) else {
        return false;
    };
    let [program, script, ..] = words.as_slice() else {
        return false;
    };
    if !matches!(program.value.as_str(), "python" | "python3")
        || !script.value.to_ascii_lowercase().ends_with(".py")
    {
        return false;
    }
    resolve_existing(root, &script.value).is_ok_and(|path| path.is_file())
}

#[cfg(test)]
mod tests {
    use crate::minimal_loop::dependency_setup::NodeDependencySetupAuthority;
    use crate::planner::step_plan::PlanStep;

    #[test]
    fn measured_workspace_python_script_failure_is_not_dependency_setup() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("verify_pipeline.py"),
            "import sys\nsys.stderr.write('records.json not found at /workspace/output/records.json\\n')\nsys.exit(1)\n",
        )
        .unwrap();
        let step = PlanStep {
            id: "verify-results".to_string(),
            kind: "verify".to_string(),
            expected_result: "pass".to_string(),
            instruction: "Run the measured ingest verification command".to_string(),
            expected_paths: Vec::new(),
            verify: vec!["python3 verify_pipeline.py".to_string()],
        };

        let report = super::super::verify_step_with_profile_setup_observed_with_offline(
            dir.path(),
            &step,
            Some("ingest"),
            NodeDependencySetupAuthority::None,
            false,
        )
        .0;

        assert!(report.dependency_missing.is_empty(), "{report:?}");
        assert_eq!(report.command_failures.len(), 1, "{report:?}");
        assert_eq!(
            report.command_failures[0].command,
            "python3 verify_pipeline.py"
        );
    }

    #[test]
    fn actual_python_dependency_install_still_requires_authority() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("pyproject.toml"),
            "[project]\nname = \"fixture\"\nversion = \"0.1.0\"\ndependencies = [\"anvil-missing-fixture\"]\n",
        )
        .unwrap();
        let step = PlanStep {
            id: "install".to_string(),
            kind: "verify".to_string(),
            expected_result: "pass".to_string(),
            instruction: "Install a dependency".to_string(),
            expected_paths: Vec::new(),
            verify: vec!["pip install -e .".to_string()],
        };

        let report = super::super::verify_step(dir.path(), &step);

        assert_eq!(
            report.dependency_missing,
            ["dependency_setup_authority_required: pip install -e ."]
        );
        assert!(report.command_failures.is_empty(), "{report:?}");
    }

    #[test]
    fn workspace_python_module_missing_is_not_external_dependency_setup() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("app")).unwrap();

        assert!(!super::is_dependency_missing_for_command(
            dir.path(),
            "python -m app.main",
            "ModuleNotFoundError: No module named 'app.tasks'",
        ));
        assert!(super::is_dependency_missing_for_command(
            dir.path(),
            "python -c 'import requests'",
            "ModuleNotFoundError: No module named 'requests'",
        ));
    }

    const CONTENT_G_STDERR: &str = "node:internal/modules/cjs/loader:1228\n  throw err;\n  ^\n\nError: Cannot find module './src/lib/persistence'\nRequire stack:\n- /workspace/smoke-check.js\n    at Module._resolveFilename (node:internal/modules/cjs/loader:1225:15) {\n  code: 'MODULE_NOT_FOUND',\n  requireStack: [ '/workspace/smoke-check.js' ]\n}";

    #[test]
    fn node_relative_module_missing_is_not_dependency_setup() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!super::is_dependency_missing_for_command(
            dir.path(),
            "node smoke-check.js",
            CONTENT_G_STDERR,
        ));
        assert!(!super::is_dependency_missing_for_command(
            dir.path(),
            "node smoke-check.js",
            "Error [ERR_MODULE_NOT_FOUND]: Cannot find module '../lib/store.mjs' imported from smoke-check.mjs",
        ));
    }

    #[test]
    fn node_missing_manifest_is_still_dependency_setup() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        assert!(super::is_dependency_missing_for_command(
            dir.path(),
            "node -e \"require('./package.json')\"",
            "Error: Cannot find module './package.json'",
        ));
        assert!(super::is_dependency_missing_for_command(
            dir.path(),
            "node check.js",
            &format!(
                "Error: Cannot find module '{}'",
                root.join("package.json").display()
            ),
        ));
        assert!(!super::is_dependency_missing_for_command(
            dir.path(),
            "node smoke-check.js",
            "Error: Cannot find module './src/lib/persistence'",
        ));
        assert!(super::is_dependency_missing_for_command(
            dir.path(),
            "node smoke-check.js",
            "Error: Cannot find module 'react'",
        ));
    }

    #[test]
    fn node_missing_module_inside_node_modules_is_still_dependency_setup() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let root = root.display();
        assert!(super::is_dependency_missing_for_command(
            dir.path(),
            "npm run build",
            &format!(
                "Error: Cannot find module '../lightningcss.darwin-arm64.node'\nRequire stack:\n- {root}/node_modules/lightningcss/node/index.js\n- {root}/node_modules/next/dist/build/index.js"
            ),
        ));
        assert!(super::is_dependency_missing_for_command(
            dir.path(),
            "npx next build",
            &format!("Error: Cannot find module '{root}/node_modules/next/dist/bin/next'"),
        ));
        assert!(!super::is_dependency_missing_for_command(
            dir.path(),
            "node smoke-check.js",
            &format!(
                "Error: Cannot find module './src/lib/persistence'\nRequire stack:\n- {root}/smoke-check.js"
            ),
        ));
    }

    #[test]
    fn node_package_module_missing_is_still_dependency_setup() {
        let dir = tempfile::tempdir().unwrap();
        assert!(super::is_dependency_missing_for_command(
            dir.path(),
            "node smoke-check.js",
            "Error: Cannot find module 'react'\nRequire stack:\n- /workspace/smoke-check.js",
        ));
    }

    #[test]
    fn node_absolute_missing_script_inside_workspace_is_not_dependency_setup() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let inside = format!(
            "Error: Cannot find module '{}'",
            root.join("verify.js").display()
        );
        assert!(!super::is_dependency_missing_for_command(
            dir.path(),
            "node verify.js",
            &inside,
        ));
        assert!(super::is_dependency_missing_for_command(
            dir.path(),
            "node verify.js",
            "Error: Cannot find module '/elsewhere/verify.js'",
        ));
    }

    #[test]
    fn node_relative_module_missing_does_not_run_dependency_lifecycle() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("smoke-check.js"),
            "require('./src/lib/persistence');\n",
        )
        .unwrap();
        let step = PlanStep {
            id: "verify-storage".to_string(),
            kind: "verify".to_string(),
            expected_result: "pass".to_string(),
            instruction: "Run the storage smoke check".to_string(),
            expected_paths: Vec::new(),
            verify: vec!["node smoke-check.js".to_string()],
        };

        let report = super::super::verify_step(dir.path(), &step);

        assert!(report.dependency_missing.is_empty(), "{report:?}");
        assert_eq!(report.command_failures.len(), 1, "{report:?}");
    }
}
