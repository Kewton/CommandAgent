use crate::planner::pack::catalog::PackLocator;

use super::confirmation::{ConfirmationIdentity, PackSelection};
use super::locale::GateOneLocale;
use super::pack_catalog;
use super::presentation::{
    contract_check_description, declaration_lines, model_profile_guidance,
    request_profile_mismatch_guidance, work_type,
};

pub fn render_gate_one_compact(
    identity: &ConfirmationIdentity,
    pack_locator: &PackLocator,
    events_path: Option<&std::path::Path>,
) -> anyhow::Result<String> {
    super::presentation::render_gate_one_compact_for_events(identity, pack_locator, events_path)
}

pub fn render_gate_one_compact_with_locale(
    identity: &ConfirmationIdentity,
    pack_locator: &PackLocator,
    events_path: Option<&std::path::Path>,
    locale: GateOneLocale,
) -> anyhow::Result<String> {
    super::presentation::render_gate_one_compact_for_events_with_locale(
        identity,
        pack_locator,
        events_path,
        locale,
    )
}

pub fn render_gate_one_compact_with_locale_and_note(
    identity: &ConfirmationIdentity,
    pack_locator: &PackLocator,
    events_path: Option<&std::path::Path>,
    locale: GateOneLocale,
    note: Option<&str>,
) -> anyhow::Result<String> {
    super::presentation::render_gate_one_compact_for_events_with_locale_and_note(
        identity,
        pack_locator,
        events_path,
        locale,
        note,
    )
}

pub(super) fn compact_card_body(
    identity: &ConfirmationIdentity,
    pack_locator: &PackLocator,
    locale: GateOneLocale,
) -> anyhow::Result<String> {
    let copy = locale.copy();
    let mut lines = vec![
        copy.compact_title.to_string(),
        format!("{}{}", copy.request_heading, identity.request),
        format!("{}{}", copy.work_heading, work_type(identity, locale)),
        compact_profile_line(identity, locale),
        format!(
            "{}{} — {}",
            copy.scope_heading,
            locale.granted_scope_summary(&crate::tools::allow_policy::effective_confirmed_scope()),
            identity.workspace
        ),
        format!(
            "{}{} / {}",
            copy.planner_model_heading, identity.pins.planner_provider, identity.pins.planner_model
        ),
        format!(
            "{}{} / {}{}",
            copy.executor_model_heading,
            identity.pins.executor_provider,
            identity.pins.executor_model,
            compact_openai_compatible_suffix(identity, copy)
        ),
    ];
    if let Some(guidance) = request_profile_mismatch_guidance(identity, locale) {
        lines.push(guidance);
    }
    if let Some(guidance) = model_profile_guidance(identity, locale) {
        lines.push(guidance);
    }
    lines.extend(declaration_lines(identity, locale));
    lines.extend(identity.contract_checks.iter().map(|check| {
        format!(
            "{}{}",
            copy.compact_check_heading,
            contract_check_description(&identity.profile, check, &identity.contract_ref, locale)
        )
    }));
    compact_pack_lines(identity, pack_locator, &mut lines, locale)?;
    lines.push(copy.compact_confirm_prompt.to_string());
    Ok(lines.join("\n"))
}

fn compact_openai_compatible_suffix(
    identity: &ConfirmationIdentity,
    copy: &super::locale::GateOneCopy,
) -> String {
    let base_url = identity.pins.openai_compatible_base_url.as_deref();
    let budget = identity.pins.openai_compatible_context_budget;
    match (base_url, budget) {
        (None, None) => String::new(),
        (Some(base_url), None) => format!(
            " [{} {base_url}]",
            copy.openai_compatible_base_url_heading
                .trim_start_matches("- ")
                .trim_end_matches(": ")
        ),
        (None, Some(budget)) => format!(
            " [{} {budget}]",
            copy.openai_compatible_context_budget_heading
                .trim_start_matches("- ")
                .trim_end_matches(": ")
        ),
        (Some(base_url), Some(budget)) => format!(
            " [{} {base_url}, {} {budget}]",
            copy.openai_compatible_base_url_heading
                .trim_start_matches("- ")
                .trim_end_matches(": "),
            copy.openai_compatible_context_budget_heading
                .trim_start_matches("- ")
                .trim_end_matches(": ")
        ),
    }
}

fn compact_profile_line(identity: &ConfirmationIdentity, locale: GateOneLocale) -> String {
    if super::generic_route::is_generic_identity(identity) {
        return locale.profile_generic_compact_line(&identity.profile);
    }
    if let Some(manifest) = identity.draft_manifest.as_ref() {
        return locale.profile_draft_line(&identity.profile, &manifest.assurance_ceiling);
    }
    format!("{}{}", locale.copy().profile_heading, identity.profile)
}

fn compact_pack_lines(
    identity: &ConfirmationIdentity,
    pack_locator: &PackLocator,
    lines: &mut Vec<String>,
    locale: GateOneLocale,
) -> anyhow::Result<()> {
    let copy = locale.copy();
    match &identity.pack {
        PackSelection::None => lines.push(format!(
            "{}{}",
            copy.additional_pack_heading, copy.none_selected
        )),
        PackSelection::Pinned {
            id, version, hash, ..
        } => {
            lines.push(format!("{}{id}@{version}", copy.additional_pack_heading));
            let observed = pack_catalog::observed_pin(pack_locator, &identity.pack)?;
            if observed.as_deref() != Some(hash) {
                lines.push(
                    locale
                        .pack_changed_warning_line(hash, observed.as_deref().unwrap_or("missing")),
                );
            } else {
                lines.push(locale.pack_consistent_line());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::planner::adjudication::contract::IntentId;
    use crate::planner::pack::catalog::{ADMITTED_PACKS, PackLocator, PackSource};
    use crate::planner::profile::ProfileId;
    use crate::tui::boundary_shell::band_catalog::value_for;
    use crate::tui::boundary_shell::confirmation::{
        ConfirmationIdentity, DraftManifestIdentity, ExecutionPins, PackSelection,
    };
    use crate::tui::boundary_shell::family_catalog::TaskFamilyId;
    use crate::tui::boundary_shell::generic_route::{
        GENERIC_EXECUTION_HONESTY_CHECK, GENERIC_FULL_MEANING, GENERIC_UNMEASURED_CONTRACT_REF,
    };
    use crate::tui::boundary_shell::route::{RouteBasis, RouteCandidate};

    use super::*;

    fn identity(pack: PackSelection) -> ConfirmationIdentity {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let route = RouteCandidate {
            profile: ProfileId::PythonCli,
            intent: IntentId::Create,
            family: TaskFamilyId::Stats,
            bases: vec![RouteBasis {
                rule: "fixture",
                observation: "stats".to_string(),
            }],
            contract_ref: "docs/cli-profile-contract.md",
        };
        ConfirmationIdentity::new(
            "create a CLI".to_string(),
            root,
            &route,
            value_for("python-cli", IntentId::Create, TaskFamilyId::Stats).unwrap(),
            ExecutionPins {
                planner_provider: "ollama".to_string(),
                planner_model: "planner".to_string(),
                executor_provider: "ollama".to_string(),
                executor_model: "executor".to_string(),
                preset: "profile".to_string(),
                think: None,
                openai_compatible_base_url: None,
                openai_compatible_context_budget: None,
            },
            pack,
        )
        .unwrap()
    }

    #[test]
    fn compact_card_stays_within_fifteen_lines_and_keeps_decision_facts() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let identity = identity(PackSelection::None);
        let card = render_gate_one_compact(&identity, &PackLocator::new(root), None).unwrap();

        assert!(card.lines().count() <= 15, "{card}");
        for required in [
            "# Gate 1 — 実行前の確認",
            "- 依頼: create a CLI",
            "- 作業内容: 新しい機能を作成 (create): Python CLI ツール",
            "- プロファイル: python-cli",
            "- 計画モデル: ollama / planner",
            "- 実行モデル: ollama / executor",
            "- 必須チェック: C1 — 実行動作",
            "- 必須チェック: C4 — 再現性",
            "- 追加の検証パック: 選択なし",
            "- 確認: [y] 実行 / [n] キャンセル / [/detail] 詳細表示",
        ] {
            assert!(card.contains(required), "{card}");
        }
        assert!(card.contains("- 変更可能な範囲: "), "{card}");
        assert!(!card.contains("確認 ID"), "{card}");
        assert!(!card.contains("CLI では /confirm"), "{card}");
    }

    const MINIMAL_ASSIST: &str = "\
schema_version: commandagent.pack.assist/v0
pack:
  id: cli-assist
  version: 1.1.0
  profile: python-cli
  intent: create
inject:
  - point: cli-validation
    source: cli_probe
    required: true
    params:
      case: normal
      fields:
        - argv
        - exit_code
        - stdout
        - stderr
      max_bytes_per_stream: 4000
";

    const MINIMAL_INGEST_ASSIST: &str = "\
schema_version: commandagent.pack.assist/v0
pack:
  id: ingest-assist
  version: 1.0.0
  profile: ingest
  intent: create
inject:
  - point: declare-ingest-inspection
    source: ingest_snapshot_structure_injected
    required: true
    params:
      max_files: 8
";

    #[test]
    fn compact_card_marks_pinned_pack_and_warns_when_its_bytes_changed() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join("packs/cli-assist/1.1.0");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("assist.yaml"), MINIMAL_ASSIST).unwrap();
        let hash = crate::planner::pack::exact_byte_hash(Some(MINIMAL_ASSIST.as_bytes()), None);
        std::fs::write(directory.join("pack.sha256"), format!("{hash}\n")).unwrap();
        let locator = PackLocator::new(temp.path());

        let mut consistent = identity(PackSelection::None);
        consistent.pack = PackSelection::Pinned {
            id: "cli-assist".to_string(),
            version: "1.1.0".to_string(),
            hash: hash.clone(),
            point: "cli-validation".to_string(),
            source: PackSource::Repository,
        };
        let current = render_gate_one_compact(&consistent, &locator, None).unwrap();
        assert!(current.lines().count() <= 15, "{current}");
        assert!(
            current.contains("- 追加の検証パック: cli-assist@1.1.0"),
            "{current}"
        );
        assert!(
            current.contains("- 検証パックの状態: バイト単位で一致"),
            "{current}"
        );

        let stale = identity(PackSelection::Pinned {
            id: "cli-assist".to_string(),
            version: "1.1.0".to_string(),
            hash: ADMITTED_PACKS[1].hash.to_string(),
            point: "cli-validation".to_string(),
            source: PackSource::Admitted,
        });
        let stale_card = render_gate_one_compact(&stale, &locator, None).unwrap();
        assert!(
            stale_card.contains("警告: 検証パックが変更されています"),
            "{stale_card}"
        );
        assert!(stale_card.lines().count() <= 15, "{stale_card}");
    }

    #[test]
    fn compact_card_fits_fifteen_lines_for_ingest_with_a_pinned_pack() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join("packs/ingest-assist/1.0.0");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("assist.yaml"), MINIMAL_INGEST_ASSIST).unwrap();
        let hash =
            crate::planner::pack::exact_byte_hash(Some(MINIMAL_INGEST_ASSIST.as_bytes()), None);
        std::fs::write(directory.join("pack.sha256"), format!("{hash}\n")).unwrap();
        let locator = PackLocator::new(temp.path());
        let route = RouteCandidate {
            profile: ProfileId::Ingest,
            intent: IntentId::Create,
            family: TaskFamilyId::List,
            bases: vec![RouteBasis {
                rule: "fixture",
                observation: "list".to_string(),
            }],
            contract_ref: "docs/ingest-profile-contract.md",
        };
        let identity = ConfirmationIdentity::new_with_locator(
            "create an ingest run".to_string(),
            temp.path(),
            &route,
            value_for("ingest", IntentId::Create, TaskFamilyId::List).unwrap(),
            ExecutionPins {
                planner_provider: "ollama".to_string(),
                planner_model: "planner".to_string(),
                executor_provider: "ollama".to_string(),
                executor_model: "executor".to_string(),
                preset: "profile".to_string(),
                think: None,
                openai_compatible_base_url: None,
                openai_compatible_context_budget: None,
            },
            PackSelection::Pinned {
                id: "ingest-assist".to_string(),
                version: "1.0.0".to_string(),
                hash,
                point: "declare-ingest-inspection".to_string(),
                source: PackSource::Repository,
            },
            &locator,
        )
        .unwrap();

        let card = render_gate_one_compact(&identity, &locator, None).unwrap();
        assert_eq!(card.lines().count(), 15, "{card}");
        for check in ["N1 —", "N2 —", "N3 —", "N4 —", "N5 —"] {
            assert!(card.contains(&format!("- 必須チェック: {check}")), "{card}");
        }
        assert!(
            card.contains("- 追加の検証パック: ingest-assist@1.0.0"),
            "{card}"
        );
        assert!(
            card.contains("- 検証パックの状態: バイト単位で一致"),
            "{card}"
        );
    }

    #[test]
    fn compact_card_flags_generic_and_draft_profiles() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let locator = PackLocator::new(root);

        let mut generic = identity(PackSelection::None);
        generic.profile = "generic".to_string();
        generic.task_family = TaskFamilyId::Unknown.as_str().to_string();
        generic.contract_ref = GENERIC_UNMEASURED_CONTRACT_REF.to_string();
        generic.contract_checks = vec![GENERIC_EXECUTION_HONESTY_CHECK.to_string()];
        generic.band_full = 0;
        generic.band_denominator = 0;
        generic.band_rate = "未計測".to_string();
        generic.band_arm = "未計測".to_string();
        generic.band_measurement = "未計測".to_string();
        generic.band_source = "未計測".to_string();
        generic.full_meaning = GENERIC_FULL_MEANING.to_string();
        let generic_card = render_gate_one_compact(&generic, &locator, None).unwrap();
        assert!(
            generic_card.contains("- プロファイル: generic / 未計測"),
            "{generic_card}"
        );
        assert!(generic_card.lines().count() <= 15, "{generic_card}");

        let mut draft = identity(PackSelection::None);
        draft.draft_manifest = Some(DraftManifestIdentity {
            source: "operator-local".to_string(),
            path: "profiles/static-site.yaml".to_string(),
            hash: "sha256:draft".to_string(),
            assurance_ceiling: "static".to_string(),
            base_profile: None,
        });
        let draft_card = render_gate_one_compact(&draft, &locator, None).unwrap();
        assert!(
            draft_card.contains("- プロファイル: python-cli（draft / 未承認 / 保証上限 static）"),
            "{draft_card}"
        );
        assert!(draft_card.lines().count() <= 15, "{draft_card}");
    }

    #[test]
    fn compact_card_enforces_the_same_complete_identity_validation() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let locator = PackLocator::new(root);

        let mut missing_value = identity(PackSelection::None);
        missing_value.band_denominator = 0;
        assert!(render_gate_one_compact(&missing_value, &locator, None).is_err());

        let mut missing_pin = identity(PackSelection::None);
        missing_pin.pack = PackSelection::Pinned {
            id: "cli-assist".to_string(),
            version: "1.1.0".to_string(),
            hash: String::new(),
            point: "cli-validation".to_string(),
            source: PackSource::Admitted,
        };
        assert!(render_gate_one_compact(&missing_pin, &locator, None).is_err());
    }

    #[test]
    fn compact_card_keeps_a_multiline_request_on_one_line() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut identity = identity(PackSelection::None);
        identity.request = "short_first\nshort_second".to_string();

        let card = render_gate_one_compact(&identity, &PackLocator::new(root), None).unwrap();

        assert!(card.contains("- 依頼: short_first short_second"), "{card}");
        assert!(card.lines().count() <= 15, "{card}");
    }

    #[test]
    fn english_locale_renders_the_compact_card_with_english_labels() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let identity = identity(PackSelection::None);
        let locator = PackLocator::new(root);

        let card =
            render_gate_one_compact_with_locale(&identity, &locator, None, GateOneLocale::En)
                .unwrap();
        assert!(card.lines().count() <= 15, "{card}");
        for required in [
            "# Gate 1 — Confirmation before execution (summary)",
            "- Request: create a CLI",
            "- Work: Create a new feature (create): Python CLI tool (python-cli) / generic (generic)",
            "- Profile: python-cli",
            "- Writable scope: ",
            "- Planner model: ollama / planner",
            "- Executor model: ollama / executor",
            "- Required check: C1 — Behavior: normal commands succeed",
            "- Required check: C4 — Reproducibility: rerunning the same case",
            "- Additional verification pack: none",
            "- Confirm: [y] run / [n] cancel / [/detail] details",
        ] {
            assert!(card.contains(required), "missing {required:?}: {card}");
        }
        assert!(!card.contains("- 依頼:"), "{card}");
        assert!(!card.contains("確認 ID"), "{card}");
    }

    #[test]
    fn compact_card_stays_japanese_for_ja_env_and_renders_english_by_default() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let identity = identity(PackSelection::None);
        let locator = PackLocator::new(root);
        let existing = render_gate_one_compact(&identity, &locator, None).unwrap();
        let english =
            render_gate_one_compact_with_locale(&identity, &locator, None, GateOneLocale::En)
                .unwrap();

        for locale in [
            GateOneLocale::Ja,
            GateOneLocale::resolve(None, None, None, None, Some("ja_JP.UTF-8")),
            GateOneLocale::resolve(None, None, None, Some("ja_JP.UTF-8"), Some("en_US.UTF-8")),
        ] {
            let rendered =
                render_gate_one_compact_with_locale(&identity, &locator, None, locale).unwrap();
            assert_eq!(rendered, existing);
        }
        for locale in [
            GateOneLocale::resolve(
                None,
                None,
                Some("C"),
                Some("ja_JP.UTF-8"),
                Some("ja_JP.UTF-8"),
            ),
            GateOneLocale::resolve(None, None, Some("POSIX"), None, None),
            GateOneLocale::resolve(None, None, Some("C.UTF-8"), None, None),
            GateOneLocale::resolve(None, None, None, None, None),
        ] {
            let rendered =
                render_gate_one_compact_with_locale(&identity, &locator, None, locale).unwrap();
            assert_eq!(rendered, english);
        }
        assert!(english.contains("- Request: create a CLI"), "{english}");
    }

    #[test]
    fn english_compact_request_heading_redacts_spaced_and_multiline_secrets() {
        use crate::sensitive_data::{SecretCatalog, install_scope, reset_scopes_for_tests};

        reset_scopes_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let workspace = std::fs::canonicalize(dir.path()).unwrap();
        let events = workspace.join("events.jsonl");
        let spaced = "SYNTHETIC_COMPACT_SPACE_A  SYNTHETIC_COMPACT_SPACE_B";
        let multiline = "SYNTHETIC_COMPACT_NL_A\nSYNTHETIC_COMPACT_NL_B";
        let mut catalog = SecretCatalog::new();
        for value in [spaced, multiline] {
            catalog
                .register_credential("SYNTHETIC_API_KEY", value)
                .unwrap();
        }
        let _scope = install_scope(catalog, Some(&workspace), Some(&events));
        crate::sensitive_data::set_current(None);
        let locator = PackLocator::new(&workspace);

        for request in [
            format!("left   {spaced}   right"),
            format!("left {multiline} right"),
        ] {
            let mut identity = identity(PackSelection::None);
            identity.request = request;
            let card = render_gate_one_compact_with_locale(
                &identity,
                &locator,
                Some(&events),
                GateOneLocale::En,
            )
            .unwrap();
            assert!(card.lines().count() <= 15, "{card}");
            assert_eq!(
                card.lines().find(|line| line.starts_with("- Request: ")),
                Some("- Request: left <redacted> right"),
                "{card}"
            );
            assert!(!card.contains(spaced), "{card}");
            assert!(!card.contains(multiline), "{card}");
        }
        reset_scopes_for_tests();
    }
}
