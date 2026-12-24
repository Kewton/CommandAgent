use std::collections::BTreeMap;
use std::path::Path;

use commandagent::minimal_loop::evidence::verify_runtime_acceptance_with_hints;
use commandagent::minimal_loop::import_scan::{
    ImportScanIssue, format_missing_import_feedback, format_missing_import_findings,
    route_bound_closure, scan_relative_imports,
};
use commandagent::minimal_loop::interaction_probe::static_html_probe_selection;
use commandagent::minimal_loop::reachability::{
    assess_repair_reachability_at_root, reachability_failure_kind,
};
use commandagent::minimal_loop::{
    build_verifier::CompileError, dependency_setup::NodeDependencySetupAuthority,
};
use commandagent::planner::interaction_qualification::qualify_interaction_evidence;
use commandagent::planner::profile::{
    ProfileSnapshot, interaction_repair_contract, profile_expected_paths, profile_generation_rules,
    profile_guidance, profile_preset_ultra_plan, profile_quality_expectations,
    profile_runtime_contract, profile_setup_scaffold_paths, verify_profile_final,
    verify_profile_invariant,
};
use commandagent::planner::profiles::nextjs;
use commandagent::planner::verify::VerificationReport;

#[derive(Debug, Default)]
struct CorpusCase {
    case_id: String,
    required_paths: Vec<String>,
    verify_commands: Vec<String>,
    required_capabilities: Vec<String>,
    required_evidence: Vec<String>,
    required_obligations: Vec<String>,
    deferred_verify_requirements: Vec<String>,
    evidence_hint_tokens: Vec<String>,
    acceptance_passed: Option<bool>,
    primary_reason: Option<String>,
    route_closure_include: Vec<String>,
    route_closure_exclude: Vec<String>,
    evidence_tiers: BTreeMap<String, String>,
    weak_evidence_contains: Vec<String>,
    weak_evidence_absent: Vec<String>,
    diagnostics_contains: Vec<String>,
    diagnostics_absent: Vec<String>,
    compile_expect: String,
    probe: Option<ProbeExpectation>,
    release_qualification: Option<ReleaseQualificationExpectation>,
    json_fields: BTreeMap<String, String>,
    fixture_contains: BTreeMap<String, Vec<String>>,
    fixture_ordered: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Default)]
struct ProbeExpectation {
    html_fixture: String,
    probe_mode: Option<String>,
    contract_hook_status: Option<String>,
    primary_present: Option<bool>,
    restart_present: Option<bool>,
    first_candidate_text: Option<String>,
    first_candidate_index: Option<usize>,
    candidate_texts: Vec<String>,
}

#[derive(Debug, Default)]
struct ReleaseQualificationExpectation {
    evidence_fixture: String,
    restart_required: bool,
    full_eligible: bool,
    evidence_status: String,
    reasons: Vec<String>,
}

/// How many deterministic shards the corpus runs as. Each directory is assigned to exactly
/// one shard by its position in the sorted list, so a directory added later lands in a shard
/// and no directory ever runs twice.
const CORPUS_SHARDS: usize = 8;

/// The corpus directories, sorted, read the same way by every shard and by the completeness
/// test.
fn corpus_case_dirs() -> Vec<std::path::PathBuf> {
    let corpus_root = Path::new("tests/corpus/apps");
    let mut case_dirs = std::fs::read_dir(corpus_root)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", corpus_root.display()))
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|ty| ty.is_dir()))
        .map(|entry| entry.path())
        .collect::<Vec<_>>();
    case_dirs.sort();
    assert!(!case_dirs.is_empty(), "corpus has no cases");
    case_dirs
}

/// The sorted positions in shard `shard`. `count` names the list the positions index, so a
/// caller cannot count one list and run another.
fn corpus_shard_positions(count: usize, shard: usize) -> Vec<usize> {
    assert!(
        shard < CORPUS_SHARDS,
        "shard {shard} is not one of {CORPUS_SHARDS}"
    );
    (shard..count).step_by(CORPUS_SHARDS).collect()
}

fn run_corpus_shard(shard: usize) {
    let case_dirs = corpus_case_dirs();
    for index in corpus_shard_positions(case_dirs.len(), shard) {
        run_corpus_case(&case_dirs[index]);
    }
}

/// The shard tests and the shard index list are generated together: deleting a shard test
/// deletes its index, so [`corpus_shards_cover_every_app_once`] fails instead of passing with
/// a shard no test runs.
macro_rules! corpus_shard_tests {
    ($(($name:ident, $index:expr)),+ $(,)?) => {
        const CORPUS_SHARD_INDICES: &[usize] = &[$($index),+];

        $(
            #[test]
            fn $name() {
                run_corpus_shard($index);
            }
        )+
    };
}

corpus_shard_tests! {
    (corpus_shard_0, 0),
    (corpus_shard_1, 1),
    (corpus_shard_2, 2),
    (corpus_shard_3, 3),
    (corpus_shard_4, 4),
    (corpus_shard_5, 5),
    (corpus_shard_6, 6),
    (corpus_shard_7, 7),
}

/// Every corpus directory runs in exactly one shard, and no shard is empty. Both failures
/// this guards are silent in the shard tests: a directory no shard claims would never run,
/// and a directory two shards claim would just run twice.
#[test]
fn corpus_shards_cover_every_app_once() {
    let dirs = corpus_case_dirs();
    let expected = (0..CORPUS_SHARDS).collect::<Vec<_>>();
    assert_eq!(
        CORPUS_SHARD_INDICES,
        expected.as_slice(),
        "the shard tests and their indices disagree"
    );
    assert!(
        dirs.len() >= CORPUS_SHARDS,
        "{} directories do not fill {CORPUS_SHARDS} shards",
        dirs.len()
    );
    let mut runs = vec![0usize; dirs.len()];
    for &shard in CORPUS_SHARD_INDICES {
        let positions = corpus_shard_positions(dirs.len(), shard);
        assert!(
            !positions.is_empty(),
            "shard {shard} is empty, so a missing case would not be noticed"
        );
        for index in positions {
            runs[index] += 1;
        }
    }
    for (dir, runs) in dirs.iter().zip(&runs) {
        assert_eq!(
            *runs,
            1,
            "{} ran {runs} times across the corpus shards",
            dir.display()
        );
    }
}

fn run_corpus_case(case_dir: &Path) {
    assert_source_only_snapshot(case_dir);
    let expectations_path = case_dir.join("expectations.toml");
    let expectations = parse_expectations(&expectations_path);
    let display = expectations.case_id.as_str();
    assert_nextjs_profile_matches_direct_impl(case_dir, display);

    let closure = route_bound_closure(case_dir, "nextjs")
        .into_iter()
        .map(|path| path.to_string_lossy().replace('\\', "/"))
        .collect::<Vec<_>>();
    for expected in &expectations.route_closure_include {
        assert!(
            closure.iter().any(|path| path == expected),
            "{display}: route closure missing {expected}; closure={closure:?}"
        );
    }
    for expected in &expectations.route_closure_exclude {
        assert!(
            !closure.iter().any(|path| path == expected),
            "{display}: route closure unexpectedly includes {expected}; closure={closure:?}"
        );
    }

    let report = verify_runtime_acceptance_with_hints(
        case_dir,
        &expectations.required_paths,
        &expectations.verify_commands,
        &expectations.required_capabilities,
        &expectations.required_evidence,
        &expectations.required_obligations,
        &expectations.deferred_verify_requirements,
        &expectations.evidence_hint_tokens,
    );
    if let Some(expected) = expectations.acceptance_passed {
        assert_eq!(
            report.passed, expected,
            "{display}: acceptance outcome mismatch; report={report:?}"
        );
    }
    if let Some(expected) = &expectations.primary_reason {
        assert_eq!(
            &report.primary_reason, expected,
            "{display}: primary reason mismatch; report={report:?}"
        );
    }
    for (evidence, expected) in &expectations.evidence_tiers {
        let actual = report
            .evidence_tiers
            .get(evidence)
            .map(String::as_str)
            .unwrap_or("absent");
        assert_eq!(
            actual, expected,
            "{display}: evidence tier mismatch for {evidence}; report={report:?}"
        );
    }
    for expected in &expectations.weak_evidence_contains {
        assert!(
            report.weak_evidence.iter().any(|item| item == expected),
            "{display}: weak evidence missing {expected}; weak={:?}; report={report:?}",
            report.weak_evidence
        );
    }
    for absent in &expectations.weak_evidence_absent {
        assert!(
            report
                .weak_evidence
                .iter()
                .all(|item| !item.contains(absent)),
            "{display}: weak evidence unexpectedly contained {absent}; weak={:?}; report={report:?}",
            report.weak_evidence
        );
    }
    for expected in &expectations.diagnostics_contains {
        assert!(
            report.diagnostics.iter().any(|item| item == expected),
            "{display}: diagnostic missing {expected}; diagnostics={:?}; report={report:?}",
            report.diagnostics
        );
    }
    for absent in &expectations.diagnostics_absent {
        assert!(
            report.diagnostics.iter().all(|item| !item.contains(absent)),
            "{display}: diagnostic unexpectedly contained {absent}; diagnostics={:?}; report={report:?}",
            report.diagnostics
        );
    }
    assert!(
        matches!(
            expectations.compile_expect.as_str(),
            "not_checked" | "build_passed" | "build_failed"
        ),
        "{display}: unsupported compile expectation {:?}",
        expectations.compile_expect
    );

    if let Some(probe) = expectations.probe {
        let html_path = case_dir.join(&probe.html_fixture);
        let html = std::fs::read_to_string(&html_path).unwrap_or_else(|err| {
            panic!("{display}: failed to read {}: {err}", html_path.display())
        });
        let observation = static_html_probe_selection(&html);
        if let Some(expected) = probe.probe_mode {
            assert_eq!(observation.probe_mode, expected, "{display}: probe mode");
        }
        if let Some(expected) = probe.contract_hook_status {
            assert_eq!(
                observation.contract_hook_status, expected,
                "{display}: contract hook status"
            );
        }
        if let Some(expected) = probe.primary_present {
            assert_eq!(
                observation.primary_present, expected,
                "{display}: primary hook"
            );
        }
        if let Some(expected) = probe.restart_present {
            assert_eq!(
                observation.restart_present, expected,
                "{display}: restart hook"
            );
        }
        if let Some(expected) = probe.first_candidate_text {
            let first = observation
                .candidate_table
                .first()
                .unwrap_or_else(|| panic!("{display}: empty candidate table"));
            assert_eq!(
                first.text_excerpt, expected,
                "{display}: first candidate text"
            );
        }
        if let Some(expected) = probe.first_candidate_index {
            let first = observation
                .candidate_table
                .first()
                .unwrap_or_else(|| panic!("{display}: empty candidate table"));
            assert_eq!(first.index, expected, "{display}: first candidate index");
        }
        if !probe.candidate_texts.is_empty() {
            let actual = observation
                .candidate_table
                .iter()
                .map(|candidate| candidate.text_excerpt.clone())
                .collect::<Vec<_>>();
            assert_eq!(
                actual
                    .iter()
                    .take(probe.candidate_texts.len())
                    .cloned()
                    .collect::<Vec<_>>(),
                probe.candidate_texts,
                "{display}: candidate text prefix; full={actual:?}"
            );
        }
    }

    if let Some(expected) = expectations.release_qualification {
        let evidence_path = case_dir.join(&expected.evidence_fixture);
        let value: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(&evidence_path).unwrap_or_else(|err| {
                panic!(
                    "{display}: failed to read {}: {err}",
                    evidence_path.display()
                )
            }),
        )
        .unwrap_or_else(|err| panic!("{display}: invalid JSON {}: {err}", evidence_path.display()));
        let actual = qualify_interaction_evidence(&value, expected.restart_required);
        assert_eq!(actual.full_eligible, expected.full_eligible, "{display}");
        assert_eq!(
            actual.evidence_status, expected.evidence_status,
            "{display}"
        );
        assert_eq!(actual.release_gate_reasons, expected.reasons, "{display}");
    }

    for (selector, expected) in &expectations.json_fields {
        assert_json_field(case_dir, display, selector, expected);
    }
    for (fixture, expected_lines) in &expectations.fixture_contains {
        assert_fixture_contains(case_dir, display, fixture, expected_lines);
    }
    for (fixture, ordered_tokens) in &expectations.fixture_ordered {
        assert_fixture_ordered(case_dir, display, fixture, ordered_tokens);
    }
}

#[test]
fn issue399_plain_javascript_nextjs_profile_stays_javascript() {
    let root = Path::new("tests/corpus/apps/issue399-nextjs-plain-js-mode");

    assert!(verify_profile_final(root, "nextjs", "plain JavaScript app").is_pass());
    let scaffold = profile_setup_scaffold_paths(root, "nextjs");
    assert!(!scaffold.iter().any(|path| path.ends_with(".tsx")));
    assert!(!scaffold.iter().any(|path| path == "tsconfig.json"));
}

#[test]
fn dangling_workspace_alias_corpus_is_reported_before_completion() {
    let root = Path::new("tests/corpus/apps/local-q1-final-tool-b-tsconfig-alias-gap");
    let missing = scan_relative_imports(root, &["fixtures/dangling-alias.tsx".to_string()])
        .expect("scan dangling alias corpus fixture");

    assert_eq!(missing.len(), 1, "{missing:?}");
    assert_eq!(missing[0].source, "fixtures/dangling-alias.tsx");
    assert_eq!(missing[0].specifier, "@/lib/tasks");
}

#[test]
fn issue842_missing_export_feedback_lists_exports_of_recorded_runs() {
    let root =
        Path::new("tests/corpus/apps/issue842-missing-export-lists-available-exports/fixtures");
    for (source, expected) in [
        (
            "src/app/api/notes/route.ts",
            "src/lib/notes.ts exports: deleteNote, getNotes, saveNote",
        ),
        (
            "src/app/page.tsx",
            "src/lib/game-logic.ts exports: Alien, Entity, GameState, GameWorld, INITIAL_WORLD, Player, Projectile, createAlienGrid, fireProjectile, updateGame",
        ),
    ] {
        let missing = scan_relative_imports(root, &[source.to_string()])
            .expect("scan issue842 corpus fixture")
            .into_iter()
            .filter(|item| matches!(item.issue, ImportScanIssue::MissingExport { .. }))
            .collect::<Vec<_>>();
        assert!(!missing.is_empty(), "{source}: no missing export reported");
        let feedback = format_missing_import_feedback(&missing);
        let findings = format_missing_import_findings(root, &missing);
        assert!(feedback.contains(expected), "{source}: {feedback}");
        assert!(
            findings.iter().all(|finding| finding.contains(expected)),
            "{source}: {findings:?}"
        );
    }
}

#[test]
fn japanese_json_persistence_goal_requires_reload_evidence() {
    let goal = "TODOアプリを作成し、データはjsonファイルで永続化してほしいです";
    let contract = interaction_repair_contract("nextjs", goal);

    assert!(
        contract
            .required_capabilities
            .contains(&"persistence".to_string())
    );
    assert!(
        contract
            .required_evidence
            .contains(&"persistence_evidence".to_string())
    );
}

#[test]
fn session_01a06793_api_method_mismatch_fails_profile_acceptance() {
    let root = Path::new("tests/corpus/apps/session-01a06793-api-method-mismatch");
    let report = verify_profile_final(root, "nextjs", "Create a TODO app on port 3011");

    assert!(!report.is_pass(), "{report:?}");
    assert!(
        report
            .profile_failures
            .iter()
            .any(|reason| reason.contains("DELETE /api/todos") && reason.contains("not exported")),
        "{report:?}"
    );
}

#[test]
fn issue1549_api_route_precedence_passes_profile_invariant() {
    let root = Path::new("tests/corpus/apps/issue1549-api-route-precedence");
    let report = verify_profile_invariant(
        root,
        "nextjs",
        "Create a simple ToDo app on port 3011",
        &ProfileSnapshot::None,
    );

    assert!(report.is_pass(), "{report:?}");
}

#[test]
fn issue430_utf8_response_window_reports_honest_api_failure() {
    let root = Path::new("tests/corpus/apps/issue430-nextjs-utf8-response-window");
    let source = std::fs::read_to_string(root.join("src/app/page.tsx")).unwrap();
    let fetch = regex::Regex::new(r#"fetch\("/api/shifts", \{ method: "POST""#).unwrap();
    let cutoff = fetch.find(&source).unwrap().end() + 4_096;
    assert!(!source.is_char_boundary(cutoff));
    assert_eq!(&source[cutoff - 1..cutoff + 2], "─");

    let goal = "Create a shift app on port 3011";
    for report in [
        verify_profile_final(root, "nextjs", goal),
        verify_profile_invariant(root, "nextjs", goal, &ProfileSnapshot::None),
    ] {
        assert!(!report.is_pass(), "{report:?}");
        assert_eq!(
            report.profile_failures,
            [
                "api_contract_failure: POST /api/shifts used by src/app/page.tsx does not check Response.ok before accepting the mutation; accepted forms: `const res = await fetch(...)` then return/throw when `!res.ok`, a simple ternary whose two branches are both `await fetch(...)` bound to the same const and checked by the same guard, or `fetch(...).then((res) => ...)` whose callback returns/throws first when `!res.ok`, is only `if (res.ok) { ... }`, or is `res.ok ? res.json() : null` with the next `.then((data) => ...)` returning/throwing first when `!data`"
            ],
            "{report:?}"
        );
    }
}

#[test]
fn foreign_compile_incident_fixture_is_not_repairable() {
    let path = Path::new(
        "tests/corpus/apps/test0816_gui_foreign_compile/fixtures/foreign-compile-error.json",
    );
    let value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let source = &value["compile_errors"][0];
    let mut report = VerificationReport::pass();
    report.compile_errors.push(CompileError {
        path: source["path"].as_str().unwrap().to_string(),
        line: source["line"].as_u64().unwrap() as usize,
        column: source["column"].as_u64().unwrap() as usize,
        message: source["message"].as_str().unwrap().to_string(),
        excerpt: String::new(),
        symbol: None,
        route_bound: source["route_bound"].as_bool(),
    });
    report.push_command_failure("npm run build", "implementation_compile_error");

    let root = path.parent().unwrap().parent().unwrap();
    let reachability = assess_repair_reachability_at_root(
        Some(root),
        &report,
        None,
        NodeDependencySetupAuthority::None,
        false,
    );

    assert!(!reachability.reachable);
    assert_eq!(
        reachability_failure_kind(&reachability),
        value["expected_blocked_requirement"].as_str().unwrap()
    );
}

fn assert_nextjs_profile_matches_direct_impl(case_dir: &Path, display: &str) {
    let goal = display;
    assert_eq!(
        verify_profile_final(case_dir, "nextjs", goal),
        nextjs::verify(case_dir, goal),
        "{display}: Next.js final verification changed behind DomainProfile"
    );
    assert_eq!(
        verify_profile_invariant(case_dir, "nextjs", goal, &ProfileSnapshot::None),
        nextjs::verify_invariant(case_dir, goal),
        "{display}: Next.js invariant verification changed behind DomainProfile"
    );
    assert_eq!(
        profile_expected_paths(case_dir, "nextjs", goal),
        nextjs::expected_paths(case_dir, goal),
        "{display}: Next.js expected paths changed behind DomainProfile"
    );
    assert_eq!(
        profile_setup_scaffold_paths(case_dir, "nextjs"),
        nextjs::setup_scaffold_paths(case_dir),
        "{display}: Next.js setup scaffold paths changed behind DomainProfile"
    );
    assert_eq!(
        profile_guidance("nextjs", goal),
        Some(nextjs::guidance(goal)),
        "{display}: Next.js guidance changed behind DomainProfile"
    );
    assert_eq!(
        profile_runtime_contract("nextjs", "create", goal),
        nextjs::runtime_contract("create", goal),
        "{display}: Next.js runtime contract changed behind DomainProfile"
    );
    assert_eq!(
        profile_generation_rules("nextjs", "implement"),
        Some(nextjs::generation_rules("implement")),
        "{display}: Next.js generation rules changed behind DomainProfile"
    );
    assert_eq!(
        profile_quality_expectations(case_dir, "nextjs", goal),
        nextjs::quality_expectations(case_dir, goal),
        "{display}: Next.js quality expectations changed behind DomainProfile"
    );
    assert_eq!(
        profile_preset_ultra_plan("nextjs", goal, "default", "create"),
        nextjs::preset_ultra_plan(goal, "default", "create"),
        "{display}: Next.js preset UltraPlan changed behind DomainProfile"
    );
}

fn assert_source_only_snapshot(case_dir: &Path) {
    for generated in ["node_modules", ".next", ".anvil", "target"] {
        assert!(
            !case_dir.join(generated).exists(),
            "{} must not contain generated directory {generated}",
            case_dir.display()
        );
    }
}

fn parse_expectations(path: &Path) -> CorpusCase {
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()));
    let mut case = CorpusCase {
        compile_expect: "not_checked".to_string(),
        ..CorpusCase::default()
    };
    let mut section = String::new();
    for (index, raw_line) in logical_toml_lines(&text) {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line
                .trim_start_matches('[')
                .trim_end_matches(']')
                .trim()
                .to_string();
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            panic!("{}:{}: expected key = value", path.display(), index + 1);
        };
        let key = key.trim();
        let value = value.trim();
        match section.as_str() {
            "" => match key {
                "case_id" => case.case_id = parse_string(value),
                "required_paths" => case.required_paths = parse_string_array(value),
                "verify_commands" => case.verify_commands = parse_string_array(value),
                "required_capabilities" => case.required_capabilities = parse_string_array(value),
                "required_evidence" => case.required_evidence = parse_string_array(value),
                "required_obligations" => case.required_obligations = parse_string_array(value),
                "deferred_verify_requirements" => {
                    case.deferred_verify_requirements = parse_string_array(value);
                }
                "evidence_hint_tokens" => case.evidence_hint_tokens = parse_string_array(value),
                "acceptance_passed" => case.acceptance_passed = Some(parse_bool(value)),
                "primary_reason" => case.primary_reason = Some(parse_string(value)),
                "source" => {
                    let _ = parse_string(value);
                }
                _ => panic!("{}:{}: unknown root key {key}", path.display(), index + 1),
            },
            "route_closure" => match key {
                "include" => case.route_closure_include = parse_string_array(value),
                "exclude" => case.route_closure_exclude = parse_string_array(value),
                _ => panic!(
                    "{}:{}: unknown route_closure key {key}",
                    path.display(),
                    index + 1
                ),
            },
            "evidence" => {
                case.evidence_tiers
                    .insert(key.to_string(), parse_tier(value));
            }
            "weak_evidence" => match key {
                "contains" => case.weak_evidence_contains = parse_string_array(value),
                "absent" => case.weak_evidence_absent = parse_string_array(value),
                _ => panic!(
                    "{}:{}: unknown weak_evidence key {key}",
                    path.display(),
                    index + 1
                ),
            },
            "diagnostics" => match key {
                "contains" => case.diagnostics_contains = parse_string_array(value),
                "absent" => case.diagnostics_absent = parse_string_array(value),
                _ => panic!(
                    "{}:{}: unknown diagnostics key {key}",
                    path.display(),
                    index + 1
                ),
            },
            "compile" => match key {
                "expect" => case.compile_expect = parse_string(value),
                _ => panic!(
                    "{}:{}: unknown compile key {key}",
                    path.display(),
                    index + 1
                ),
            },
            "probe" => {
                let probe = case.probe.get_or_insert_with(ProbeExpectation::default);
                match key {
                    "html_fixture" => probe.html_fixture = parse_string(value),
                    "probe_mode" => probe.probe_mode = Some(parse_string(value)),
                    "contract_hook_status" => {
                        probe.contract_hook_status = Some(parse_string(value));
                    }
                    "primary_present" => probe.primary_present = Some(parse_bool(value)),
                    "restart_present" => probe.restart_present = Some(parse_bool(value)),
                    "first_candidate_text" => {
                        probe.first_candidate_text = Some(parse_string(value));
                    }
                    "first_candidate_index" => {
                        probe.first_candidate_index = Some(parse_usize(value));
                    }
                    "candidate_texts" => probe.candidate_texts = parse_string_array(value),
                    _ => panic!("{}:{}: unknown probe key {key}", path.display(), index + 1),
                }
            }
            "release_qualification" => {
                let expected = case
                    .release_qualification
                    .get_or_insert_with(ReleaseQualificationExpectation::default);
                match key {
                    "evidence_fixture" => expected.evidence_fixture = parse_string(value),
                    "restart_required" => expected.restart_required = parse_bool(value),
                    "full_eligible" => expected.full_eligible = parse_bool(value),
                    "evidence_status" => expected.evidence_status = parse_string(value),
                    "reasons" => expected.reasons = parse_string_array(value),
                    _ => panic!(
                        "{}:{}: unknown release_qualification key {key}",
                        path.display(),
                        index + 1
                    ),
                }
            }
            "json_fields" => {
                case.json_fields
                    .insert(key.to_string(), parse_string(value));
            }
            "fixture_contains" => {
                case.fixture_contains
                    .insert(key.to_string(), parse_string_array(value));
            }
            "fixture_ordered" => {
                case.fixture_ordered
                    .insert(key.to_string(), parse_string_array(value));
            }
            _ => panic!(
                "{}:{}: unknown expectations section [{}]",
                path.display(),
                index + 1,
                section
            ),
        }
    }
    if case.case_id.is_empty() {
        case.case_id = path
            .parent()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .unwrap_or("unknown")
            .to_string();
    }
    case
}

fn assert_fixture_contains(
    case_dir: &Path,
    display: &str,
    fixture: &str,
    expected_lines: &[String],
) {
    let fixture_path = case_dir.join(fixture);
    let text = std::fs::read_to_string(&fixture_path).unwrap_or_else(|err| {
        panic!(
            "{display}: failed to read fixture {}: {err}",
            fixture_path.display()
        )
    });
    for expected in expected_lines {
        assert!(
            text.contains(expected),
            "{display}: fixture {fixture} missing expected text {expected:?}"
        );
    }
}

fn assert_fixture_ordered(
    case_dir: &Path,
    display: &str,
    fixture: &str,
    ordered_tokens: &[String],
) {
    let fixture_path = case_dir.join(fixture);
    let text = std::fs::read_to_string(&fixture_path).unwrap_or_else(|err| {
        panic!(
            "{display}: failed to read fixture {}: {err}",
            fixture_path.display()
        )
    });
    let mut cursor = 0usize;
    for token in ordered_tokens {
        let offset = text[cursor..].find(token).unwrap_or_else(|| {
            panic!(
                "{display}: fixture {fixture} missing ordered token {token:?} after byte {cursor}"
            )
        });
        cursor += offset + token.len();
    }
}

fn assert_json_field(case_dir: &Path, display: &str, selector: &str, expected: &str) {
    let Some((fixture, field_path)) = selector.split_once(':') else {
        panic!("{display}: json_fields selector must be <fixture>:<field>, got {selector}");
    };
    let json_path = case_dir.join(fixture);
    let text = std::fs::read_to_string(&json_path)
        .unwrap_or_else(|err| panic!("{display}: failed to read {}: {err}", json_path.display()));
    let value: serde_json::Value = serde_json::from_str(&text)
        .unwrap_or_else(|err| panic!("{display}: invalid json {}: {err}", json_path.display()));
    let actual = json_scalar_at_path(&value, field_path).unwrap_or_else(|| {
        panic!(
            "{display}: json field {field_path} missing or non-scalar in {}",
            json_path.display()
        )
    });
    assert_eq!(
        actual, expected,
        "{display}: json field mismatch for {selector}"
    );
}

fn json_scalar_at_path(value: &serde_json::Value, path: &str) -> Option<String> {
    let mut current = value;
    for segment in path.split('.') {
        current = current.get(segment)?;
    }
    match current {
        serde_json::Value::String(value) => Some(value.clone()),
        serde_json::Value::Bool(value) => Some(value.to_string()),
        serde_json::Value::Number(value) => Some(value.to_string()),
        serde_json::Value::Null => Some("null".to_string()),
        serde_json::Value::Array(_) | serde_json::Value::Object(_) => None,
    }
}

fn strip_comment(line: &str) -> &str {
    let mut in_string = false;
    let mut escaped = false;
    for (index, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = in_string;
            continue;
        }
        if ch == '"' {
            in_string = !in_string;
            continue;
        }
        if ch == '#' && !in_string {
            return &line[..index];
        }
    }
    line
}

fn logical_toml_lines(text: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut pending = String::new();
    let mut pending_line = 0usize;
    for (index, raw_line) in text.lines().enumerate() {
        let line = strip_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if pending.is_empty() {
            pending_line = index;
            pending.push_str(line);
        } else {
            pending.push(' ');
            pending.push_str(line);
        }
        if pending.contains('=') && array_bracket_depth(&pending) > 0 {
            continue;
        }
        out.push((pending_line, std::mem::take(&mut pending)));
    }
    if !pending.is_empty() {
        out.push((pending_line, pending));
    }
    out
}

fn array_bracket_depth(line: &str) -> i32 {
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escaped = false;
    for ch in line.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = in_string;
            continue;
        }
        if ch == '"' {
            in_string = !in_string;
            continue;
        }
        if in_string {
            continue;
        }
        match ch {
            '[' => depth += 1,
            ']' => depth -= 1,
            _ => {}
        }
    }
    depth
}

fn parse_string(value: &str) -> String {
    let value = value.trim();
    assert!(
        value.starts_with('"') && value.ends_with('"'),
        "expected string: {value}"
    );
    unescape_basic(&value[1..value.len() - 1])
}

fn parse_string_array(value: &str) -> Vec<String> {
    let value = value.trim();
    assert!(
        value.starts_with('[') && value.ends_with(']'),
        "expected array: {value}"
    );
    let inner = value[1..value.len() - 1].trim();
    if inner.is_empty() {
        return Vec::new();
    }
    split_array_items(inner)
        .into_iter()
        .map(parse_string)
        .collect()
}

fn split_array_items(value: &str) -> Vec<&str> {
    let mut items = Vec::new();
    let mut start = 0;
    let mut in_string = false;
    let mut escaped = false;
    for (index, ch) in value.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = in_string;
            continue;
        }
        if ch == '"' {
            in_string = !in_string;
            continue;
        }
        if ch == ',' && !in_string {
            items.push(value[start..index].trim());
            start = index + 1;
        }
    }
    items.push(value[start..].trim());
    items
}

fn parse_tier(value: &str) -> String {
    match parse_string(value).to_ascii_lowercase().as_str() {
        "strong" => "strong".to_string(),
        "weak" => "weak".to_string(),
        "absent" => "absent".to_string(),
        other => panic!("unknown evidence tier {other}"),
    }
}

fn parse_bool(value: &str) -> bool {
    match value.trim() {
        "true" => true,
        "false" => false,
        other => panic!("expected bool: {other}"),
    }
}

fn parse_usize(value: &str) -> usize {
    value
        .trim()
        .parse::<usize>()
        .unwrap_or_else(|err| panic!("expected usize {value}: {err}"))
}

fn unescape_basic(value: &str) -> String {
    value
        .replace(r#"\""#, "\"")
        .replace(r#"\\"#, "\\")
        .replace(r#"\n"#, "\n")
}
