//! Issue #1607: the rotated-run notice is carried as the existing Gate 1 card
//! note for full and compact CLI cards, not printed outside the card sink, and
//! is not added to the GUI card.

use std::path::Path;

use commandagent::planner::adjudication::contract::IntentId;
use commandagent::planner::pack::catalog::PackLocator;
use commandagent::planner::profile::ProfileId;
use commandagent::tui::boundary_shell::BoundaryShell;
use commandagent::tui::boundary_shell::ambiguity::{
    ClassifierProvenance, ProposalStatus, RouteProposal,
};
use commandagent::tui::boundary_shell::compact_presentation::render_gate_one_compact_with_locale_and_note;
use commandagent::tui::boundary_shell::confirmation::{
    ConfirmationIdentity, ExecutionPins, PackSelection,
};
use commandagent::tui::boundary_shell::family_catalog::TaskFamilyId;
use commandagent::tui::boundary_shell::locale::GateOneLocale;
use commandagent::tui::boundary_shell::presentation::{
    render_gate_one_for_events_with_locale_and_note, render_gate_one_for_gui,
};
use commandagent::tui::boundary_shell::route::{RouteBasis, RouteCandidate};

fn proposal() -> RouteProposal {
    RouteProposal {
        selected: Some(RouteCandidate {
            profile: ProfileId::Ingest,
            intent: IntentId::Create,
            family: TaskFamilyId::List,
            bases: vec![RouteBasis {
                rule: "fixture",
                observation: "list".to_string(),
            }],
            contract_ref: "docs/ingest-profile-contract.md",
        }),
        alternatives: Vec::new(),
        classifier: ClassifierProvenance {
            used: false,
            provider: "ollama".to_string(),
            model: "planner".to_string(),
            prompt_version: "fixture",
            candidate_keys: Vec::new(),
            raw_response_hash: None,
            parse_reason: "deterministic_unique".to_string(),
        },
        status: ProposalStatus::AwaitingConfirmation,
        confirmation_required: true,
    }
}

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

fn identity(root: &Path) -> ConfirmationIdentity {
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let workspace = workspace.canonicalize().unwrap();
    let mut shell = BoundaryShell::new(root.join("state/boundary-confirmations"), None);
    shell
        .begin_gate_one(
            proposal(),
            "create the report",
            &workspace,
            pins(),
            PackSelection::None,
        )
        .unwrap()
        .clone()
}

#[test]
fn rotated_notice_is_a_gate_one_card_note_for_full_and_compact_cards_only() {
    let temp = tempfile::tempdir().unwrap();
    let identity = identity(temp.path());
    let locator = PackLocator::new(env!("CARGO_MANIFEST_DIR"));
    let note = "Note: new run event stream: /workspace/.commandagent/runs/run-2/events.jsonl";
    assert_eq!(note.lines().count(), 1);

    for locale in [GateOneLocale::En, GateOneLocale::Ja] {
        let full = render_gate_one_for_events_with_locale_and_note(
            &identity,
            &locator,
            None,
            locale,
            Some(note),
        )
        .unwrap();
        assert!(full.contains(note), "{full}");
        assert_eq!(full.matches(note).count(), 1, "{full}");
        assert!(full.trim_end().ends_with(note), "{full}");
        let compact = render_gate_one_compact_with_locale_and_note(
            &identity,
            &locator,
            None,
            locale,
            Some(note),
        )
        .unwrap();
        assert!(compact.contains(note), "{compact}");
        assert_eq!(compact.matches(note).count(), 1, "{compact}");
        assert!(compact.trim_end().ends_with(note), "{compact}");
        let without =
            render_gate_one_compact_with_locale_and_note(&identity, &locator, None, locale, None)
                .unwrap();
        assert_eq!(compact, format!("{without}\n\n{note}"), "{locale:?}");
    }

    let gui = render_gate_one_for_gui(&identity, &locator).unwrap();
    assert!(!gui.contains(note), "{gui}");
    assert!(!gui.contains("new run event stream"), "{gui}");
}
