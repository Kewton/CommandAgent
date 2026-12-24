//! Issue #1559: the python-cli README step check accepts every launch form of
//! the resolved program (path, `-m <module>`, `PYTHONPATH=src` prefix, mapped
//! console script) while keeping the existing direct-path rule and the old
//! `cli` profile contract. New forms are rejected outside a closed fence or a
//! section heading, and the repair text names the accepted forms.

use std::path::{Path, PathBuf};

use commandagent::config::PromptLayout;
use commandagent::minimal_loop::dependency_setup::NodeDependencySetupAuthority;
use commandagent::planner::repair::{RepairContext, build_repair_prompt_with_context};
use commandagent::planner::step_plan::PlanStep;
use commandagent::planner::verify::{
    VerificationReport, verify_step_with_profile_setup_observed_with_offline_and_events,
};
use serde_json::Value;

const CORPUS: &str = "tests/corpus/apps/issue1559-readme-launch-forms";
const CHECK_COMMAND: &str = "anvil-cli-check:readme_structure";
const MISSING: &str = "cli_readme_structure:cli_invocation_missing";

fn corpus_path(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(CORPUS)
        .join(relative)
}

fn verify_readme(root: &Path, profile: Option<&str>) -> VerificationReport {
    let step = PlanStep {
        id: "verify-readme".to_string(),
        kind: "verify".to_string(),
        expected_result: "pass".to_string(),
        instruction: "Verify README usage.".to_string(),
        expected_paths: Vec::new(),
        verify: vec![CHECK_COMMAND.to_string()],
    };
    verify_step_with_profile_setup_observed_with_offline_and_events(
        root,
        &step,
        profile,
        NodeDependencySetupAuthority::None,
        true,
        None,
    )
    .0
}

fn write_files(root: &Path, files: &[String]) {
    for rel in files {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "print('ok')\n").unwrap();
    }
}

fn write_pyproject(root: &Path, fixture: Option<&str>) {
    if let Some(fixture) = fixture {
        let content = std::fs::read_to_string(corpus_path(&format!("fixtures/{fixture}"))).unwrap();
        std::fs::write(root.join("pyproject.toml"), content).unwrap();
    }
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|item| item.as_str().unwrap().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn issue1559_launch_form_corpus() {
    let raw = std::fs::read_to_string(corpus_path("fixtures/cases.json")).unwrap();
    let cases: Value = serde_json::from_str(&raw).unwrap();
    for case in cases["cases"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        let dir = tempfile::tempdir().unwrap();
        write_files(dir.path(), &strings(&case["files"]));
        write_pyproject(dir.path(), case["pyproject"].as_str());
        let readme = std::fs::read_to_string(corpus_path(&format!(
            "fixtures/readmes/{}",
            case["readme"].as_str().unwrap()
        )))
        .unwrap();
        std::fs::write(dir.path().join("README.md"), readme).unwrap();

        let report = verify_readme(dir.path(), Some("python-cli"));
        let expect = case["expect"].as_str().unwrap();
        if expect == "pass" {
            assert!(report.is_pass(), "{id}: {report:?}");
        } else {
            assert!(!report.is_pass(), "{id}: unexpectedly passed");
            assert!(
                report
                    .profile_failures
                    .iter()
                    .any(|reason| reason == expect),
                "{id}: expected {expect}, got {:?}",
                report.profile_failures
            );
        }
    }
}

fn copy_tree(source: &Path, target: &Path) {
    for entry in std::fs::read_dir(source).unwrap().flatten() {
        let path = entry.path();
        let destination = target.join(entry.file_name());
        if path.is_dir() {
            std::fs::create_dir_all(&destination).unwrap();
            copy_tree(&path, &destination);
        } else if path.is_file() {
            std::fs::copy(&path, &destination).unwrap();
        }
    }
}

#[test]
fn issue1559_recorded_readmes_pass_for_the_resolved_src_program() {
    let recorded = Path::new(env!("CARGO_MANIFEST_DIR")).join(".commandmate/evidence/recorded");
    let Ok(entries) = std::fs::read_dir(&recorded) else {
        return;
    };
    let mut runs = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.join("README.md").is_file())
        .collect::<Vec<_>>();
    runs.sort();
    assert!(!runs.is_empty(), "recorded evidence has no run directories");
    for run in runs {
        let dir = tempfile::tempdir().unwrap();
        copy_tree(&run, dir.path());
        let report = verify_readme(dir.path(), Some("python-cli"));
        assert!(report.is_pass(), "{}: {report:?}", run.display());
    }
}

#[test]
fn issue1559_old_cli_profile_contract_is_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("cli")).unwrap();
    std::fs::write(dir.path().join("cli/main.py"), "print('ok')\n").unwrap();
    std::fs::write(
        dir.path().join("README.md"),
        "# Tool\n\n## Beispiel\n\npython3 cli/main.py --help\n",
    )
    .unwrap();

    assert!(verify_readme(dir.path(), Some("cli")).is_pass());

    std::fs::write(
        dir.path().join("README.md"),
        "# Tool\n\n```bash\npython3 cli/main.py --help\n```\n",
    )
    .unwrap();
    let report = verify_readme(dir.path(), Some("cli"));
    assert!(
        report
            .profile_failures
            .iter()
            .any(|reason| reason == "cli_readme_structure:usage_section_missing"),
        "{report:?}"
    );
}

#[test]
fn issue1559_wrong_module_gets_accepted_forms_and_readme_only_fix_passes() {
    let dir = tempfile::tempdir().unwrap();
    write_files(dir.path(), &["src/app/main.py".to_string()]);
    write_pyproject(dir.path(), Some("pyproject-app.toml"));
    std::fs::write(
        dir.path().join("README.md"),
        "# Demo\n\n## Usage\n\n```sh\npython3 -m app.other --help\n```\n",
    )
    .unwrap();

    let report = verify_readme(dir.path(), Some("python-cli"));
    assert!(!report.is_pass());
    assert!(
        report
            .profile_failures
            .iter()
            .any(|reason| reason == MISSING),
        "{report:?}"
    );

    let context = RepairContext {
        profile: Some("python-cli".to_string()),
        overall_goal: Some("Build a small CLI".to_string()),
        workspace_root: Some(dir.path().to_path_buf()),
        prompt_layout: PromptLayout::Stable,
        ..RepairContext::default()
    };
    let prompt = build_repair_prompt_with_context("verify-readme", &report, &context);
    assert!(prompt.contains(MISSING), "{prompt}");
    for needle in [
        "python3 src/app/main.py",
        "python3 -m app.main",
        "PYTHONPATH=src python3 -m app.main",
        "app --help",
        "README.md only",
    ] {
        assert!(
            prompt.contains(needle),
            "repair prompt missing {needle:?}: {prompt}"
        );
    }

    let fixed = std::fs::read_to_string(corpus_path("fixtures/readmes/module-fenced.md")).unwrap();
    std::fs::write(dir.path().join("README.md"), fixed).unwrap();
    let repaired = verify_readme(dir.path(), Some("python-cli"));
    assert!(repaired.is_pass(), "{repaired:?}");
}

#[test]
fn issue1559_repair_guidance_is_absent_for_other_profile_failures() {
    let dir = tempfile::tempdir().unwrap();
    write_files(dir.path(), &["src/app/main.py".to_string()]);
    let mut report = VerificationReport::pass();
    report.push_profile_failure("cli_readme_structure:usage_section_missing");
    let context = RepairContext {
        profile: Some("python-cli".to_string()),
        overall_goal: Some("Build a small CLI".to_string()),
        workspace_root: Some(dir.path().to_path_buf()),
        prompt_layout: PromptLayout::Stable,
        ..RepairContext::default()
    };
    let prompt = build_repair_prompt_with_context("verify-readme", &report, &context);
    assert!(!prompt.contains("python3 -m app.main"), "{prompt}");
}
