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
