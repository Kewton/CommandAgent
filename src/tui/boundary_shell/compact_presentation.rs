use crate::planner::pack::catalog::PackLocator;

use super::confirmation::{ConfirmationIdentity, PackSelection};
use super::pack_catalog;
use super::presentation::{contract_check_description, work_type};

const COMPACT_CONFIRM_PROMPT: &str = "- 確認: [y] 実行 / [n] キャンセル / [/detail] 詳細表示";

pub fn render_gate_one_compact(
    identity: &ConfirmationIdentity,
    pack_locator: &PackLocator,
    events_path: Option<&std::path::Path>,
) -> anyhow::Result<String> {
    super::presentation::render_gate_one_compact_for_events(identity, pack_locator, events_path)
}

pub(super) fn compact_card_body(
    identity: &ConfirmationIdentity,
    pack_locator: &PackLocator,
) -> anyhow::Result<String> {
    let mut lines = vec![
        "# Gate 1 — 実行前の確認（概要）".to_string(),
        format!("- 依頼: {}", identity.request),
        format!("- 作業内容: {}", work_type(identity)),
        compact_profile_line(identity),
        format!("- 変更可能な範囲: {}", identity.workspace),
        format!(
            "- 計画モデル: {} / {}",
            identity.pins.planner_provider, identity.pins.planner_model
        ),
        format!(
            "- 実行モデル: {} / {}",
            identity.pins.executor_provider, identity.pins.executor_model
        ),
    ];
    lines.extend(identity.contract_checks.iter().map(|check| {
        format!(
            "- 必須チェック: {}",
            contract_check_description(&identity.profile, check, &identity.contract_ref)
        )
    }));
    compact_pack_lines(identity, pack_locator, &mut lines)?;
    lines.push(COMPACT_CONFIRM_PROMPT.to_string());
    Ok(lines.join("\n"))
}

fn compact_profile_line(identity: &ConfirmationIdentity) -> String {
    if super::generic_route::is_generic_identity(identity) {
        return format!("- プロファイル: {} / 未計測", identity.profile);
    }
    if let Some(manifest) = identity.draft_manifest.as_ref() {
        return format!(
            "- プロファイル: {}（draft / 未承認 / 保証上限 {}）",
            identity.profile, manifest.assurance_ceiling
        );
    }
    format!("- プロファイル: {}", identity.profile)
}

fn compact_pack_lines(
    identity: &ConfirmationIdentity,
    pack_locator: &PackLocator,
    lines: &mut Vec<String>,
) -> anyhow::Result<()> {
    match &identity.pack {
        PackSelection::None => lines.push("- 追加の検証パック: 選択なし".to_string()),
        PackSelection::Pinned {
            id, version, hash, ..
        } => {
            lines.push(format!("- 追加の検証パック: {id}@{version}"));
            let observed = pack_catalog::observed_pin(pack_locator, &identity.pack)?;
            if observed.as_deref() != Some(hash) {
                lines.push(format!(
                    "- 警告: 検証パックが変更されています (確認済み {hash}, 現在 {})",
                    observed.as_deref().unwrap_or("missing")
                ));
            } else {
                lines.push("- 検証パックの状態: バイト単位で一致".to_string());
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
}
