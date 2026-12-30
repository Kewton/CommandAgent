use std::path::Path;

use commandagent::planner::adjudication::contract::IntentId;
use commandagent::planner::pack::catalog::PackLocator;
use commandagent::planner::profile::ProfileId;
use commandagent::planner::required_checks::required_checks_for;
use commandagent::tui::boundary_shell::band_catalog::BandValue;
use commandagent::tui::boundary_shell::confirmation::{
    ConfirmationIdentity, ExecutionPins, PackSelection,
};
use commandagent::tui::boundary_shell::family_catalog::TaskFamilyId;
use commandagent::tui::boundary_shell::locale::{FullMeaningKey, GateOneLocale};
use commandagent::tui::boundary_shell::presentation::render_gate_one_with_locale;
use commandagent::tui::boundary_shell::route::{RouteBasis, RouteCandidate};

fn pins() -> ExecutionPins {
    ExecutionPins {
        planner_provider: "ollama".to_string(),
        planner_model: "planner".to_string(),
        executor_provider: "ollama".to_string(),
        executor_model: "executor".to_string(),
        preset: "profile".to_string(),
        think: None,
        openai_compatible_base_url: None,
        openai_compatible_context_budget: None,
    }
}

fn nextjs_identity(root: &Path, request: &str) -> ConfirmationIdentity {
    let candidate = RouteCandidate {
        profile: ProfileId::Nextjs,
        intent: IntentId::Create,
        family: TaskFamilyId::Unknown,
        bases: vec![RouteBasis {
            rule: "fixture",
            observation: "fixture".to_string(),
        }],
        contract_ref: "docs/nextjs-profile-contract.md",
    };
    let band = commandagent::tui::boundary_shell::unmeasured_route::band_for(&candidate).unwrap();
    ConfirmationIdentity::new(
        request.to_string(),
        root,
        &candidate,
        band,
        pins(),
        PackSelection::None,
    )
    .unwrap()
}

#[test]
fn required_checks_cover_wordless_apps_and_closed_static_shapes() {
    for request in [
        "Create a quiz app",
        "Create a calculator app",
        "Create a counter app",
        "Create a weather dashboard",
        "Create a Pomodoro timer",
        "Create a kanban board",
        "Create an expense tracker",
        "Create a survey app",
        "Create a reservation form",
        "Create an inventory table",
        "電卓アプリを作ってください",
        "天気ダッシュボードを作成してください",
    ] {
        let checks = required_checks_for("nextjs", "create", request);
        assert!(
            checks.iter().any(|check| check == "browser_route"),
            "{request}"
        );
        assert!(
            checks.iter().any(|check| check == "interaction_state"),
            "{request}"
        );
    }
    for request in [
        "Create a static page",
        "Build a Next.js static site",
        "Make the static website.",
        "静的なページを作って",
        "Next.js で静的なページを作成してください",
    ] {
        let checks = required_checks_for("nextjs", "create", request);
        assert!(
            checks.iter().any(|check| check == "browser_route"),
            "{request}"
        );
        assert!(
            !checks.iter().any(|check| check == "interaction_state"),
            "{request}"
        );
    }
    for request in [
        "Create a quiz app, not a static page",
        "Create a static page instead of a static page",
        "Build a static site rather than a static site",
        "Create more than just a static page",
        "Turn this static page into a quiz",
        "Create a static page, then make it a quiz",
        "Make the static page a quiz",
        "Create a static about page",
        "静的なページではなく、クイズを作って",
        "静的なページをやめて、計算できるようにして",
        "Create a static typing app",
        "Create a static analysis tool",
        "Create a static assets folder",
        "静的解析アプリを作って",
        "静的型付けツールを作って",
    ] {
        let checks = required_checks_for("nextjs", "create", request);
        assert!(
            checks.iter().any(|check| check == "interaction_state"),
            "{request}"
        );
    }
}

fn fixture_identity(
    root: &Path,
    profile: &'static str,
    intent: IntentId,
    request: &str,
) -> ConfirmationIdentity {
    let candidate = RouteCandidate {
        profile: ProfileId::parse(profile),
        intent,
        family: TaskFamilyId::Unknown,
        bases: vec![RouteBasis {
            rule: "fixture",
            observation: "fixture".to_string(),
        }],
        contract_ref: "docs/fixture-contract.md",
    };
    let band = BandValue {
        profile,
        intent,
        family: TaskFamilyId::Unknown,
        full: 0,
        denominator: 0,
        display_rate: "未計測",
        arm: "未計測",
        measurement: "未計測",
        source: "未計測",
        full_meaning: "fixture full meaning",
    };
    ConfirmationIdentity::new(
        request.to_string(),
        root,
        &candidate,
        &band,
        pins(),
        PackSelection::None,
    )
    .unwrap()
}

fn required_strings(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| (*id).to_string()).collect()
}

#[test]
fn card_lists_and_meaning_follow_the_single_required_checks_source() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let locator = PackLocator::new(root);
    let temp = tempfile::tempdir().unwrap();

    let default_request = "Create a calculator app";
    let default = nextjs_identity(temp.path(), default_request);
    assert_eq!(
        default.contract_checks,
        required_checks_for("nextjs", "create", default_request)
    );
    assert!(
        default
            .contract_checks
            .iter()
            .any(|check| check == "interaction_state")
    );

    let static_request = "Create a static page";
    let static_identity = nextjs_identity(temp.path(), static_request);
    assert_eq!(
        static_identity.contract_checks,
        required_checks_for("nextjs", "create", static_request)
    );
    assert_eq!(
        static_identity.contract_checks,
        required_strings(&["build", "browser_route", "T1_testimony"])
    );
    for locale in [GateOneLocale::En, GateOneLocale::Ja] {
        let card = render_gate_one_with_locale(&static_identity, &locator, locale).unwrap();
        assert!(
            !card.contains("- interaction_state —"),
            "{locale:?}: {card}"
        );
        assert!(
            card.contains(locale.static_interaction_omitted_line()),
            "{locale:?}: {card}"
        );
        assert!(
            card.contains(locale.full_meaning_text(FullMeaningKey::NextjsStaticPage)),
            "{locale:?}: {card}"
        );
        if locale == GateOneLocale::Ja {
            assert!(!card.contains("不合格"), "{card}");
            assert!(card.contains("partial のまま"), "{card}");
            assert!(
                card.contains("通信が終わらないため確かめていない"),
                "{card}"
            );
        } else {
            assert!(
                card.contains("not verified because network activity did not finish"),
                "{card}"
            );
        }
    }

    for request in [
        "Create an about page",
        "Create a static about page",
        "Create a static page for pricing",
        "Create a static page about the team",
    ] {
        let identity = nextjs_identity(temp.path(), request);
        assert_eq!(
            identity.contract_checks,
            required_checks_for("nextjs", "create", request)
        );
        assert!(
            identity
                .contract_checks
                .iter()
                .any(|check| check == "interaction_state"),
            "{request}"
        );
        let card = render_gate_one_with_locale(&identity, &locator, GateOneLocale::En).unwrap();
        assert!(
            !card.contains(GateOneLocale::En.static_interaction_omitted_line()),
            "{request}: {card}"
        );
    }
}

#[test]
fn card_checks_equal_required_checks_across_profiles_intents_and_overlays() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/corpus/apps/issue117-draft-profile/extension-root");
    let _ = commandagent::planner::extension_profiles::register(&root);
    let temp = tempfile::tempdir().unwrap();

    let cases: &[(&'static str, &str, &[&str])] = &[
        (
            "nextjs",
            "Create a calculator app",
            &[
                "build",
                "browser_route",
                "interaction_state",
                "T1_testimony",
            ],
        ),
        (
            "nextjs",
            "Create a static page",
            &["build", "browser_route", "T1_testimony"],
        ),
        ("data", "Create a pipeline", &["E1", "E2", "E3", "E4"]),
        ("python-cli", "Create a CLI", &["C1", "C2", "C3", "C4"]),
        (
            "ingest",
            "Create an ingest pipeline",
            &["N1", "N2", "N3", "N4", "N5"],
        ),
        ("generic", "Create a note", &["create_acceptance"]),
        (
            "external-draft",
            "Create a draft artifact",
            &["create_acceptance"],
        ),
        (
            "static-site",
            "Create a requested site",
            &["create_acceptance"],
        ),
        (
            "acme-nextjs",
            "Create a calculator app",
            &[
                "build",
                "browser_route",
                "interaction_state",
                "T1_testimony",
            ],
        ),
        (
            "acme-nextjs",
            "Create a static page",
            &["build", "browser_route", "T1_testimony"],
        ),
    ];
    for &(profile, request, expected_create) in cases {
        for intent in [IntentId::Create, IntentId::Fix, IntentId::Investigate] {
            let identity = fixture_identity(temp.path(), profile, intent, request);
            let required = required_checks_for(profile, intent.as_str(), request);
            assert_eq!(
                identity.contract_checks, required,
                "{profile} {intent:?} {request}"
            );
            if intent == IntentId::Create {
                assert_eq!(
                    identity.contract_checks,
                    required_strings(expected_create),
                    "{profile} {request}"
                );
            }
        }
    }
}

#[test]
fn existing_card_profiles_keep_their_create_checks() {
    let temp = tempfile::tempdir().unwrap();
    for (profile, expected) in [
        ("data", &["E1", "E2", "E3", "E4"][..]),
        ("python-cli", &["C1", "C2", "C3", "C4"][..]),
        ("ingest", &["N1", "N2", "N3", "N4", "N5"][..]),
        ("generic", &["create_acceptance"][..]),
    ] {
        let identity = fixture_identity(temp.path(), profile, IntentId::Create, "Create a thing");
        assert_eq!(
            identity.contract_checks,
            required_strings(expected),
            "{profile}"
        );
    }
}

#[test]
fn overlay_profile_over_nextjs_delegates_required_checks() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/corpus/apps/issue117-draft-profile/extension-root");
    commandagent::planner::extension_profiles::register(&root).unwrap();
    assert!(commandagent::planner::required_checks::profile_requires_browser_route("acme-nextjs"));
    let checks = required_checks_for("acme-nextjs", "create", "Create a calculator app");
    assert!(checks.iter().any(|check| check == "browser_route"));
    assert!(checks.iter().any(|check| check == "interaction_state"));
    let static_checks = required_checks_for("acme-nextjs", "create", "Create a static page");
    assert!(static_checks.iter().any(|check| check == "browser_route"));
    assert!(
        !static_checks
            .iter()
            .any(|check| check == "interaction_state")
    );
}

#[test]
fn every_profile_with_a_browser_release_gate_returns_browser_route_for_create() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/corpus/apps/issue117-draft-profile/extension-root");
    let _ = commandagent::planner::extension_profiles::register(&root);
    for id in commandagent::planner::profile::ProfileRuntimeRegistry::registered() {
        let name = id.as_str().to_string();
        if commandagent::planner::required_checks::profile_requires_browser_route(&name) {
            let checks = required_checks_for(&name, "create", "Create a calculator app");
            assert!(
                checks.iter().any(|check| check == "browser_route"),
                "{name}: {checks:?}"
            );
        }
    }
}

fn contract_test_config(root: &Path) -> commandagent::config::Config {
    let mut cfg = commandagent::config::Config::from_cli(
        <commandagent::cli::Cli as clap::Parser>::parse_from(["commandagent", "--ux-demo"]),
    )
    .unwrap();
    cfg.workspace_root = root.to_path_buf();
    cfg.state_dir = root.join("state");
    cfg.eval_events_path = Some(root.join("events.jsonl"));
    cfg.profile = "nextjs".to_string();
    cfg.profile_explicit = true;
    cfg.completion_contract_path = None;
    cfg
}

fn contract_json(capabilities: &[&str], evidence: &[&str]) -> String {
    serde_json::to_string_pretty(&serde_json::json!({
        "required_paths": [],
        "verify_commands": [],
        "required_capabilities": capabilities,
        "required_evidence": evidence,
    }))
    .unwrap()
}

fn apply_card_context(
    identity: &mut ConfirmationIdentity,
    requirement: commandagent::planner::required_checks::ContractRequirement,
    goal: &str,
) {
    let context = commandagent::tui::boundary_shell::GateOneContractContext {
        requirement,
        goal: goal.to_string(),
    };
    identity.apply_card_contract_context(Some(&context));
}

fn write_jsonl(path: &Path, events: &[serde_json::Value]) {
    let text = events
        .iter()
        .map(|event| serde_json::to_string(event).unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(path, format!("{text}\n")).unwrap();
}

fn stop_event(assurance: &str, final_acceptance: &str, release_gate: &str) -> serde_json::Value {
    serde_json::json!({
        "event": "tui_command_stop",
        "status": "completed",
        "ok": true,
        "effective_profile": "nextjs",
        "assurance_level": assurance,
        "assurance_reason": "",
        "runtime_acceptance_status": "pass",
        "final_acceptance_status": final_acceptance,
        "release_gate_status": release_gate,
    })
}

fn final_event_with_checks(
    added: Option<&[&str]>,
    final_acceptance: &str,
    release_gate: &str,
) -> serde_json::Value {
    let mut event = serde_json::json!({
        "event": "plan_final_contract",
        "profile": "nextjs",
        "final_acceptance_status": final_acceptance,
        "release_gate_status": release_gate,
    });
    if let Some(added) = added {
        event["contract_added_checks"] = serde_json::json!(added);
    }
    event
}

#[test]
fn card_and_verdict_tables_match_for_static_option_variants() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let cfg = contract_test_config(root);
    let temp = tempfile::tempdir().unwrap();
    for request in [
        "Create a static page",
        "Create a static page --style compact",
        "Create a static page --prompt-layout legacy",
        "Create a static page --profile nextjs",
        "Create  a static page",
    ] {
        let dispatch = format!("/ultra-plan-run --profile nextjs {request}");
        let verdict_goal = commandagent::tui::slash::parse_slash(&dispatch, &cfg)
            .unwrap()
            .goal;
        let card_goal = commandagent::tui::boundary_shell::confirmation::card_goal_for_dispatch(
            &cfg, "nextjs", request,
        );
        assert_eq!(card_goal, verdict_goal, "{request}");
        let mut identity = nextjs_identity(temp.path(), request);
        apply_card_context(
            &mut identity,
            commandagent::planner::required_checks::ContractRequirement::None,
            &card_goal,
        );
        assert_eq!(
            identity.contract_checks,
            required_strings(&["build", "browser_route", "T1_testimony"]),
            "{request}"
        );
        assert_eq!(
            identity.contract_checks,
            required_checks_for("nextjs", "create", &verdict_goal),
            "{request}"
        );
    }
}

#[test]
fn contract_known_or_unreadable_changes_the_static_card() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let locator = PackLocator::new(root);
    let temp = tempfile::tempdir().unwrap();
    let contract_path = temp.path().join("contract.json");
    std::fs::write(
        &contract_path,
        contract_json(&["stateful_interaction"], &[]),
    )
    .unwrap();
    let mut cfg = contract_test_config(temp.path());
    cfg.completion_contract_path = Some(contract_path.clone());
    let known = commandagent::planner::required_checks::ContractRequirement::from_config(&cfg);
    assert!(matches!(
        known,
        commandagent::planner::required_checks::ContractRequirement::Known { .. }
    ));
    let goal = commandagent::tui::boundary_shell::confirmation::card_goal_for_dispatch(
        &cfg,
        "nextjs",
        "Create a static page",
    );
    let mut with_contract = nextjs_identity(temp.path(), "Create a static page");
    apply_card_context(&mut with_contract, known.clone(), &goal);
    assert!(
        with_contract
            .contract_checks
            .iter()
            .any(|check| check == "interaction_state")
    );
    let card = render_gate_one_with_locale(&with_contract, &locator, GateOneLocale::En).unwrap();
    assert!(card.contains("- interaction_state —"), "{card}");
    let base = commandagent::planner::required_checks::RequiredChecks::new(required_checks_for(
        "nextjs", "create", &goal,
    ));
    let (verdict, added) =
        commandagent::planner::required_checks::resolve_required_checks_with_contract(
            base,
            &["stateful_interaction".to_string()],
            &[],
            &known,
        );
    assert_eq!(verdict.into_ids(), with_contract.contract_checks);
    assert_eq!(added, vec!["interaction_state".to_string()]);

    std::fs::write(&contract_path, contract_json(&[], &["browser_interaction"])).unwrap();
    let evidence_requirement =
        commandagent::planner::required_checks::ContractRequirement::from_config(&cfg);
    let mut evidence_contract = nextjs_identity(temp.path(), "Create a static page");
    apply_card_context(&mut evidence_contract, evidence_requirement, &goal);
    assert!(
        evidence_contract
            .contract_checks
            .iter()
            .any(|check| check == "interaction_state"),
        "contract evidence names must count on the card"
    );

    let mut without_contract = nextjs_identity(temp.path(), "Create a static page");
    apply_card_context(
        &mut without_contract,
        commandagent::planner::required_checks::ContractRequirement::None,
        &goal,
    );
    assert!(
        !without_contract
            .contract_checks
            .iter()
            .any(|check| check == "interaction_state")
    );

    cfg.completion_contract_path = Some(temp.path().join("unreadable.json"));
    std::fs::write(temp.path().join("unreadable.json"), "{not json").unwrap();
    let unreadable = commandagent::planner::required_checks::ContractRequirement::from_config(&cfg);
    assert_eq!(
        unreadable,
        commandagent::planner::required_checks::ContractRequirement::Unreadable
    );
    let mut unreadable_card = nextjs_identity(temp.path(), "Create a static page");
    apply_card_context(&mut unreadable_card, unreadable, &goal);
    assert!(
        unreadable_card
            .contract_checks
            .iter()
            .any(|check| check == "interaction_state")
    );
    let without =
        render_gate_one_with_locale(&without_contract, &locator, GateOneLocale::En).unwrap();
    let unreadable_text =
        render_gate_one_with_locale(&unreadable_card, &locator, GateOneLocale::En).unwrap();
    assert_ne!(without, unreadable_text);
}

#[test]
fn contract_added_check_reason_is_shown_for_full_and_partial_results() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(temp.path().join(".commandagent")).unwrap();
    std::fs::write(
        temp.path().join(".commandagent/config.toml"),
        "lang = \"en\"\n",
    )
    .unwrap();
    let identity = nextjs_identity(temp.path(), "Create a static page");
    let events = temp.path().join("events.jsonl");
    for (assurance, final_status, gate, full) in [
        ("full", "full_success", "pass", true),
        ("partial", "partial", "partial", false),
    ] {
        write_jsonl(
            &events,
            &[
                final_event_with_checks(Some(&["interaction_state"]), final_status, gate),
                stop_event(assurance, final_status, gate),
            ],
        );
        let sheet =
            commandagent::tui::boundary_shell::sheet::generate(&identity, Some(&events), true)
                .unwrap();
        assert_eq!(sheet.full, full, "{assurance}: {}", sheet.markdown);
        assert!(
            sheet.markdown.contains("## Contract-added checks"),
            "{assurance}: {}",
            sheet.markdown
        );
        assert!(
            sheet
                .markdown
                .contains("- interaction_state: check added by the contract's requirements"),
            "{assurance}: {}",
            sheet.markdown
        );
    }
}

#[test]
fn contract_added_reason_subtracts_card_checks_and_uses_only_the_latest_run() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(temp.path().join(".commandagent")).unwrap();
    std::fs::write(
        temp.path().join(".commandagent/config.toml"),
        "lang = \"en\"\n",
    )
    .unwrap();
    let mut card_with_contract = nextjs_identity(temp.path(), "Create a static page");
    apply_card_context(
        &mut card_with_contract,
        commandagent::planner::required_checks::ContractRequirement::Known {
            capabilities: vec!["stateful_interaction".to_string()],
            evidence: Vec::new(),
        },
        "Create a static page",
    );
    let events = temp.path().join("events.jsonl");
    write_jsonl(
        &events,
        &[
            final_event_with_checks(Some(&["interaction_state"]), "full_success", "pass"),
            stop_event("full", "full_success", "pass"),
        ],
    );
    let with_field = commandagent::tui::boundary_shell::sheet::generate(
        &card_with_contract,
        Some(&events),
        true,
    )
    .unwrap();
    write_jsonl(
        &events,
        &[
            final_event_with_checks(None, "full_success", "pass"),
            stop_event("full", "full_success", "pass"),
        ],
    );
    let without_field = commandagent::tui::boundary_shell::sheet::generate(
        &card_with_contract,
        Some(&events),
        true,
    )
    .unwrap();
    assert!(!with_field.markdown.contains("Contract-added checks"));
    assert_eq!(with_field.markdown, without_field.markdown);

    let static_card = nextjs_identity(temp.path(), "Create a static page");
    write_jsonl(
        &events,
        &[
            final_event_with_checks(Some(&["interaction_state"]), "full_success", "pass"),
            stop_event("full", "full_success", "pass"),
            serde_json::json!({"event": "tui_command_start", "command": "/ultra-plan-run"}),
            serde_json::json!({"event": "run_start"}),
            final_event_with_checks(None, "full_success", "pass"),
            stop_event("full", "full_success", "pass"),
        ],
    );
    let second_run =
        commandagent::tui::boundary_shell::sheet::generate(&static_card, Some(&events), true)
            .unwrap();
    assert!(
        !second_run.markdown.contains("Contract-added checks"),
        "{}",
        second_run.markdown
    );

    write_jsonl(
        &events,
        &[
            final_event_with_checks(None, "full_success", "pass"),
            stop_event("full", "full_success", "pass"),
            serde_json::json!({"event": "run_start"}),
            final_event_with_checks(Some(&["interaction_state"]), "full_success", "pass"),
            stop_event("full", "full_success", "pass"),
        ],
    );
    let latest =
        commandagent::tui::boundary_shell::sheet::generate(&static_card, Some(&events), true)
            .unwrap();
    assert!(
        latest.markdown.contains("## Contract-added checks"),
        "{}",
        latest.markdown
    );

    std::fs::write(
        temp.path().join(".commandagent/config.toml"),
        "lang = \"ja\"\n",
    )
    .unwrap();
    let ja = commandagent::tui::boundary_shell::sheet::generate(&static_card, Some(&events), true)
        .unwrap();
    assert!(
        ja.markdown.contains("契約の求めで増えた確かめ"),
        "{}",
        ja.markdown
    );
}

#[test]
fn old_events_without_the_field_and_corpus_fixtures_still_read() {
    let fixture_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/corpus/apps/issue1610-contract-added-checks/fixtures");
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(temp.path().join(".commandagent")).unwrap();
    std::fs::write(
        temp.path().join(".commandagent/config.toml"),
        "lang = \"en\"\n",
    )
    .unwrap();
    let identity = nextjs_identity(temp.path(), "Create a static page");
    for (file, expect_reason) in [
        ("events-with-field.jsonl", true),
        ("events-without-field.jsonl", false),
        ("events-with-empty-field.jsonl", false),
    ] {
        let path = fixture_root.join(file);
        let events = std::fs::read_to_string(&path).unwrap();
        assert!(
            events.contains("\"plan_final_contract\""),
            "{file}: {events}"
        );
        assert!(
            events.contains("\"ultra_final_acceptance\""),
            "{file}: {events}"
        );
        let sheet =
            commandagent::tui::boundary_shell::sheet::generate(&identity, Some(&path), true)
                .unwrap();
        assert!(sheet.full, "{file}: {}", sheet.markdown);
        assert_eq!(
            sheet.markdown.contains("## Contract-added checks"),
            expect_reason,
            "{file}: {}",
            sheet.markdown
        );
        if expect_reason {
            assert!(
                sheet
                    .markdown
                    .contains("check added by the contract's requirements"),
                "{file}: {}",
                sheet.markdown
            );
        }
    }
}

#[test]
fn missing_and_empty_contract_added_checks_read_the_same_in_readers() {
    let fixture_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/corpus/apps/issue1610-contract-added-checks/fixtures");
    let missing_text =
        std::fs::read_to_string(fixture_root.join("events-without-field.jsonl")).unwrap();
    let empty_text =
        std::fs::read_to_string(fixture_root.join("events-with-empty-field.jsonl")).unwrap();
    assert!(!missing_text.contains("contract_added_checks"));
    assert!(
        empty_text.contains("\"contract_added_checks\":[]"),
        "{empty_text}"
    );

    // Corpus reader: both fixtures parse to the same events once the empty field is dropped.
    let missing_events = missing_text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect::<Vec<_>>();
    let empty_events = empty_text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(missing_events.len(), empty_events.len());
    for (missing, mut empty) in missing_events.iter().zip(empty_events.iter().cloned()) {
        if empty["event"].as_str() == Some("tui_command_stop") {
            assert_eq!(missing, &empty);
        } else {
            assert_eq!(empty["contract_added_checks"], serde_json::json!([]));
            empty
                .as_object_mut()
                .unwrap()
                .remove("contract_added_checks");
            assert_eq!(missing, &empty);
        }
    }

    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(temp.path().join(".commandagent")).unwrap();
    std::fs::write(
        temp.path().join(".commandagent/config.toml"),
        "lang = \"en\"\n",
    )
    .unwrap();
    let identity = nextjs_identity(temp.path(), "Create a static page");
    let events_path = temp.path().join("events.jsonl");
    let read_all = |text: &str| {
        std::fs::write(&events_path, text).unwrap();
        // REPL reader: the acceptance sheet generated for the REPL.
        let repl =
            commandagent::tui::boundary_shell::sheet::generate(&identity, Some(&events_path), true)
                .unwrap();
        // GUI reader: the GUI server renders the same sheet through the failed-fallback entry.
        let gui = commandagent::tui::boundary_shell::sheet::generate_or_failed_fallback(
            &identity,
            Some(&events_path),
            true,
            false,
        )
        .unwrap();
        let stop_event =
            commandagent::eval_events::latest_tui_command_stop_event(Some(&events_path));
        // Summary projection inputs from the same events.
        let snapshot = commandagent::eval_events::latest_completion_snapshot(Some(&events_path));
        let projection = commandagent::eval_events::project_completion(true, &snapshot);
        (repl, gui, stop_event, snapshot, projection)
    };
    let missing = read_all(&missing_text);
    let empty = read_all(&empty_text);
    assert_eq!(missing, empty);
}
