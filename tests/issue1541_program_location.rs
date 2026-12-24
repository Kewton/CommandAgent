//! Issue #1541: one python-cli program location for contract, scaffold, pending
//! list, repair targets and the README check.

use std::path::Path;

use commandagent::planner::profile::{
    profile_deterministic_step_plan, profile_expected_paths, profile_preset_ultra_plan,
    profile_quality_expectations, verify_profile_final,
};
use commandagent::planner::profiles::python_cli::entry_identity::{EntryIdentity, assess};
use commandagent::planner::profiles::python_cli::program_location::{
    RequestText, parse_request_text, phase_id, resolve,
};
use commandagent::planner::step_plan::{PlanStep, StepPlan};
use serde_json::Value;

const CORPUS: &str = "tests/corpus/apps/issue1541-program-location/fixtures/cases.json";

fn corpus() -> Value {
    let raw = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(CORPUS)).unwrap();
    serde_json::from_str(&raw).unwrap()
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

fn phase_prompt(layout: &str, goal: &str, id: &str, task: &str) -> String {
    match layout {
        "legacy" => format!(
            "Original ultra goal: {goal}\nProfile: python-cli\nStyle: default\nIntent: create\nPhase id: {id}\nPhase task: {task}\n\nWorkspace snapshot:\n- none"
        ),
        "stable" => format!(
            "Profile generation rules:\n- Profile python-cli: create pyproject.toml plus exactly one src/<package>/main.py. Derive <package> from an explicit requested .py filename; otherwise preserve the existing project identity or use app.\n\nProfile runtime contract:\n- Preserve pyproject.toml and src/<package>/main.py.\n\nDeterministic verification preference:\n- python3 -m compileall -q src\n\nOriginal ultra goal: {goal}\nProfile: python-cli\nStyle: default\nIntent: create\nPhase id: {id}\nPhase task: {task}\n\nWorkspace snapshot:\n- none"
        ),
        _ => goal.to_string(),
    }
}

fn request_for(case: &Value) -> String {
    let layout = case["layout"].as_str().unwrap_or("plain");
    match layout {
        "legacy" | "stable" => phase_prompt(
            layout,
            case["original_goal"].as_str().unwrap(),
            case["phase_id"].as_str().unwrap_or("cli-scaffold"),
            case["phase_task"].as_str().unwrap_or(""),
        ),
        "raw" => case["raw"].as_str().unwrap().to_string(),
        _ => case["original_goal"].as_str().unwrap().to_string(),
    }
}

fn write_main(root: &Path, rel: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "print('ok')\n").unwrap();
}

fn write_pyproject(root: &Path, package: &str) {
    std::fs::write(
        root.join("pyproject.toml"),
        format!(
            "[project]\nname = \"{package}\"\nversion = \"0.1.0\"\n\n[project.scripts]\n{package} = \"{package}.main:main\"\n"
        ),
    )
    .unwrap();
}

#[test]
fn issue1541_corpus_contract_scaffold_pending_agree() {
    let corpus = corpus();
    for case in corpus["cases"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        let root = tempfile::tempdir().unwrap();
        for existing in strings(&case["existing"]) {
            write_main(root.path(), &existing);
        }
        let request = request_for(case);

        if let Some(needles) = case["expect_correction_contains"].as_array() {
            let error = resolve(root.path(), &request).unwrap_err();
            for needle in needles {
                let needle = needle.as_str().unwrap();
                assert!(
                    error.reason().contains(needle),
                    "{id}: {needle:?} not in {}",
                    error.reason()
                );
            }
            continue;
        }

        let expected = case["expect_entrypoint"].as_str().unwrap();
        let expected_paths = vec!["pyproject.toml".to_string(), expected.to_string()];
        let location = resolve(root.path(), &request).unwrap();
        assert_eq!(location.entrypoint, expected, "{id}: resolve");
        assert_eq!(
            profile_expected_paths(root.path(), "python-cli", &request),
            expected_paths,
            "{id}: contract"
        );
        assert_eq!(
            profile_quality_expectations(root.path(), "python-cli", &request).required_artifacts,
            expected_paths,
            "{id}: pending list"
        );
        if let Some(expected_phase_id) = case["phase_id"].as_str() {
            assert_eq!(
                phase_id(&request),
                Some(expected_phase_id),
                "{id}: phase id"
            );
            let scaffold =
                profile_deterministic_step_plan(root.path(), "python-cli", &request, &request)
                    .expect("setup scaffold plan")
                    .plan;
            assert_eq!(
                scaffold.steps[0].expected_paths, expected_paths,
                "{id}: scaffold plan"
            );
        } else {
            assert!(
                profile_deterministic_step_plan(root.path(), "python-cli", &request, &request)
                    .is_none(),
                "{id}: plain goal has no phase plan"
            );
        }
    }
}

#[test]
fn issue1541_deterministic_setup_plan_ignores_manifest_example_names() {
    let root = tempfile::tempdir().unwrap();
    let preset = profile_preset_ultra_plan(
        "python-cli",
        "--pattern で行を絞り込む CLI コマンドを作ってください",
        "default",
        "create",
    )
    .unwrap();
    let phase = &preset.phases[0];
    assert!(
        phase.prompt.contains("greet.py becomes src/greet/main.py"),
        "{}",
        phase.prompt
    );
    let prompt = phase_prompt("legacy", &preset.goal, &phase.id, &phase.prompt);
    let expected = ["pyproject.toml", "src/app/main.py"];

    assert_eq!(
        profile_expected_paths(root.path(), "python-cli", &prompt).as_slice(),
        expected,
        "contract"
    );
    assert_eq!(
        profile_quality_expectations(root.path(), "python-cli", &prompt)
            .required_artifacts
            .as_slice(),
        expected,
        "pending list"
    );
    let scaffold = profile_deterministic_step_plan(root.path(), "python-cli", &prompt, &prompt)
        .expect("setup template")
        .plan;
    assert_eq!(
        scaffold.steps[0].expected_paths.as_slice(),
        expected,
        "scaffold plan"
    );
    assert!(
        !scaffold.steps[0]
            .expected_paths
            .iter()
            .any(|path| path.contains("greet")),
        "{:?}",
        scaffold.steps[0].expected_paths
    );
}

#[test]
fn issue1541_multiple_paragraph_goal_is_kept_for_the_entry_check() {
    let corpus = corpus();
    for case in corpus["assess_cases"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        let root = tempfile::tempdir().unwrap();
        for existing in strings(&case["existing"]) {
            write_main(root.path(), &existing);
        }
        let request = phase_prompt(
            "legacy",
            case["original_goal"].as_str().unwrap(),
            "add-filtering",
            case["phase_task"].as_str().unwrap_or("Add a --skip flag."),
        );
        let entry = case["plan_entry"].as_str().unwrap();
        let plan = StepPlan {
            goal: request,
            steps: vec![PlanStep {
                id: "implement".to_string(),
                kind: "implement".to_string(),
                expected_result: "pass".to_string(),
                instruction: format!("Implement the CLI in {entry}."),
                expected_paths: vec![entry.to_string()],
                verify: Vec::new(),
            }],
        };
        let outcome = assess(root.path(), &plan);
        if case["expect_admitted"].as_bool().unwrap_or(false) {
            assert_eq!(outcome, EntryIdentity::Admitted, "{id}");
            continue;
        }
        let EntryIdentity::Repairable(reason) = outcome else {
            panic!("{id}: expected Repairable, got {outcome:?}");
        };
        for needle in strings(&case["expect_repairable_contains"]) {
            assert!(reason.contains(&needle), "{id}: {needle:?} not in {reason}");
        }
    }
}

#[test]
fn issue1541_header_like_line_inside_a_paragraph_is_not_an_envelope() {
    let text = "Build a CLI that filters lines.\n\nA note mentions Original ultra goal: in a sentence.\nKeep the note.";
    assert!(matches!(
        parse_request_text(text),
        Ok(RequestText::Plain(_))
    ));
}

#[test]
fn issue1541_two_programs_are_still_rejected_at_final_acceptance() {
    let corpus = corpus();
    for case in corpus["final_cases"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        let root = tempfile::tempdir().unwrap();
        for main in strings(&case["mains"]) {
            write_main(root.path(), &main);
        }
        write_pyproject(root.path(), "app");
        let report =
            verify_profile_final(root.path(), "python-cli", case["goal"].as_str().unwrap());
        assert!(!report.is_pass(), "{id}");
        let expected = case["expect_contains"].as_str().unwrap();
        assert!(
            report
                .profile_failures
                .iter()
                .any(|failure| failure.contains(expected)),
            "{id}: {:?}",
            report.profile_failures
        );
    }
}
