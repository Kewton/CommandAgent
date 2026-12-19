use anyhow::{Context, bail};

use crate::planner::pack::catalog::PackLocator;

use super::acceptance::{NextAction, TerminalPresentation};
use super::confirmation::{ConfirmationIdentity, PackSelection};
use super::pack_catalog;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GateOneSurface {
    Cli,
    CliCompact,
    Gui,
}

const GATE_ONE_FIELD_HEADINGS: &[&str] = &["- 依頼: "];

const GATE_ONE_BOUNDARY_HEADINGS: &[&str] = &[
    "# Gate 1 — 実行前の確認",
    "## 実行する内容",
    "- プロファイル: ",
    "- manifest: ",
    "- overlay: ",
    "- 作業内容: ",
    "- この作業として判定した根拠: ",
    "- 契約の参照先: ",
    "## 必須チェック",
    "## 類似実行の結果",
    "- 全必須チェックに合格した実行: ",
    "- 比較対象: ",
    "- 類似実行の平均所要時間: ",
    "- 証跡の参照先: ",
    "- 合格の条件: ",
    "## ファイルへのアクセス",
    "- 変更可能な範囲: ",
    "## モデルとプリセット",
    "- 計画モデル: ",
    "- 実行モデル: ",
    "- 計画プリセット: ",
    "- プリセット: ",
    "- Ollama thinking: ",
    "- Recovery Plan 自動実行上限: ",
    "- Plan 実行総数の上限: ",
    "- 時間・コストの上限目安: ",
    "- 追加の検証パック: ",
    "- 検証パックの完全一致 ID: ",
    "- 検証パックの供給元: ",
    "- 検証箇所: ",
    "- 検証パックの状態: ",
    "- 警告: ",
    "- ほかに利用可能な検証パック: ",
    "## 確認",
    "- 確認 ID (内容が1つでも変わると ID も変わります): ",
    "これは提案であり、実行結果ではありません。",
    "実行前にこの ID と完全一致する内容を確認してください。",
];

pub fn render_gate_one(
    identity: &ConfirmationIdentity,
    pack_locator: &PackLocator,
) -> anyhow::Result<String> {
    render_gate_one_for_events(identity, pack_locator, None)
}

pub fn render_gate_one_for_events(
    identity: &ConfirmationIdentity,
    pack_locator: &PackLocator,
    events_path: Option<&std::path::Path>,
) -> anyhow::Result<String> {
    render_gate_one_for_surface(identity, pack_locator, GateOneSurface::Cli, events_path)
}

pub fn render_gate_one_for_gui(
    identity: &ConfirmationIdentity,
    pack_locator: &PackLocator,
) -> anyhow::Result<String> {
    render_gate_one_for_surface(identity, pack_locator, GateOneSurface::Gui, None)
}

pub(super) fn render_gate_one_compact_for_events(
    identity: &ConfirmationIdentity,
    pack_locator: &PackLocator,
    events_path: Option<&std::path::Path>,
) -> anyhow::Result<String> {
    render_gate_one_for_surface(
        identity,
        pack_locator,
        GateOneSurface::CliCompact,
        events_path,
    )
}

fn render_gate_one_for_surface(
    identity: &ConfirmationIdentity,
    pack_locator: &PackLocator,
    surface: GateOneSurface,
    events_path: Option<&std::path::Path>,
) -> anyhow::Result<String> {
    validate_complete_identity_with_locator(identity, pack_locator)?;
    if surface == GateOneSurface::CliCompact {
        let raw = super::compact_presentation::compact_card_body(identity, pack_locator)?;
        return Ok(crate::eval_events::final_sink_with_format(
            &raw,
            events_path,
            Some(std::path::Path::new(&identity.workspace)),
            GATE_ONE_FIELD_HEADINGS,
            GATE_ONE_BOUNDARY_HEADINGS,
            None,
            None,
            |heading, value| (heading == "- 依頼: ").then(|| inline(value)),
        ));
    }
    let card_hash = identity.card_hash()?;
    let mut lines = vec![
        "# Gate 1 — 実行前の確認".to_string(),
        String::new(),
        "## 実行する内容".to_string(),
        String::new(),
        format!("- 依頼: {}", identity.request),
        format!("- 作業内容: {}", work_type(identity)),
        format!(
            "- この作業として判定した根拠: {}",
            identity.route_bases.join("; ")
        ),
        format!("- 契約の参照先: {}", identity.contract_ref),
        String::new(),
        "## 必須チェック".to_string(),
        String::new(),
    ];
    if let Some(manifest) = identity.draft_manifest.as_ref() {
        let mut profile_lines = vec![
            format!(
                "- プロファイル: {}（draft / 未承認 / 保証上限 {}）",
                identity.profile, manifest.assurance_ceiling
            ),
            format!("- manifest: {}", manifest.hash),
        ];
        if let Some(base) = manifest.base_profile.as_ref() {
            profile_lines.push(format!(
                "- overlay: {} / base: {}（admitted） / source: {} / {}",
                identity.profile, base, manifest.source, manifest.hash
            ));
        }
        lines.splice(5..5, profile_lines);
    }
    if super::generic_route::is_generic_identity(identity) {
        lines.splice(
            5..5,
            [
                format!("- プロファイル: {}（未計測）", identity.profile),
                format!("- {}", super::generic_route::GENERIC_GATE_ONE_NOTICE),
            ],
        );
    }
    lines.extend(identity.contract_checks.iter().map(|check| {
        format!(
            "- {}",
            contract_check_description(&identity.profile, check, &identity.contract_ref)
        )
    }));
    lines.extend([
        String::new(),
        "## 類似実行の結果".to_string(),
        String::new(),
        format!(
            "- 全必須チェックに合格した実行: {}件中{}件 ({})",
            identity.band_denominator, identity.band_full, identity.band_rate
        ),
        format!(
            "- 比較対象: {}; {} までの証跡",
            identity.band_arm, identity.band_measurement
        ),
        duration_estimate_line(identity),
        format!("- 証跡の参照先: {}", identity.band_source),
        format!("- 合格の条件: {}", full_meaning(identity)),
        String::new(),
        "## ファイルへのアクセス".to_string(),
        String::new(),
        format!("- 変更可能な範囲: {}", identity.workspace),
        String::new(),
        "## モデルとプリセット".to_string(),
        String::new(),
        format!(
            "- 計画モデル: {} / {}",
            identity.pins.planner_provider, identity.pins.planner_model
        ),
        format!(
            "- 実行モデル: {} / {}",
            identity.pins.executor_provider, identity.pins.executor_model
        ),
        match surface {
            GateOneSurface::Cli => format!("- 計画プリセット: {}", identity.pins.preset),
            GateOneSurface::Gui => format!(
                "- プリセット: {} 既定（選択したプロファイルの標準設定）",
                identity.pins.preset
            ),
            GateOneSurface::CliCompact => {
                unreachable!("compact Gate 1 cards render before the full card")
            }
        },
    ]);
    if let Some(think) = identity.pins.think {
        lines.push(format!("- Ollama thinking: {}", think.as_str()));
    }
    lines.push(format!(
        "- Recovery Plan 自動実行上限: {} 回（初回実行を除く）",
        identity.recovery_plan_auto_runs
    ));
    lines.push(format!(
        "- Plan 実行総数の上限: {} 回（初回 1 回 + Recovery {} 回）",
        u16::from(identity.recovery_plan_auto_runs) + 1,
        identity.recovery_plan_auto_runs
    ));
    lines.push(format!(
        "- 時間・コストの上限目安: 単一 Plan 実行の最大 {} 倍",
        u16::from(identity.recovery_plan_auto_runs) + 1
    ));
    render_pack(identity, pack_locator, &mut lines)?;
    // Read the alternatives through the same locator as the selection, so the
    // list here names the supply sources and hashes a card can actually choose.
    let candidates = pack_locator.selectable(&identity.profile, &identity.intent);
    let alternatives = candidates
        .iter()
        .filter(|pack| match &identity.pack {
            PackSelection::Pinned { id, version, .. } => pack.id != *id || pack.version != *version,
            PackSelection::None => true,
        })
        .map(|pack| {
            format!(
                "{}@{} / {} / {}",
                pack.id, pack.version, pack.hash, pack.source
            )
        })
        .collect::<Vec<_>>();
    lines.push(if alternatives.is_empty() {
        "- ほかに利用可能な検証パック: なし".to_string()
    } else {
        format!("- ほかに利用可能な検証パック: {}", alternatives.join("; "))
    });
    lines.extend([
        String::new(),
        "## 確認".to_string(),
        String::new(),
        format!("- 確認 ID (内容が1つでも変わると ID も変わります): {card_hash}"),
        "これは提案であり、実行結果ではありません。".to_string(),
        match surface {
            GateOneSurface::Cli => format!("実行前にこの ID と完全一致する内容を確認してください。CLI では /confirm {card_hash} を使用します。"),
            GateOneSurface::Gui => {
                "実行前にこの ID と完全一致する内容を確認してください。".to_string()
            }
            GateOneSurface::CliCompact => {
                unreachable!("compact Gate 1 cards render before the full card")
            }
        },
    ]);
    let raw = lines.join("\n");
    Ok(crate::eval_events::final_sink_with_format(
        &raw,
        events_path,
        Some(std::path::Path::new(&identity.workspace)),
        GATE_ONE_FIELD_HEADINGS,
        GATE_ONE_BOUNDARY_HEADINGS,
        None,
        None,
        |heading, value| (heading == "- 依頼: ").then(|| inline(value)),
    ))
}

fn duration_estimate_line(identity: &ConfirmationIdentity) -> String {
    match super::band_catalog::duration_for_labels(
        &identity.profile,
        &identity.intent,
        &identity.task_family,
    ) {
        Some(estimate) => format!(
            "- 類似実行の平均所要時間: 平均 {:.1} 分 ({}件)",
            estimate.average_minutes(),
            estimate.sample_count
        ),
        None => "- 類似実行の平均所要時間: 未計測".to_string(),
    }
}

fn inline(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn work_type(identity: &ConfirmationIdentity) -> String {
    let profile = match identity.profile.as_str() {
        "python-cli" => "Python CLI ツール",
        "nextjs" => "Web アプリ",
        "data" => "データ処理パイプライン",
        "ingest" => "データ取り込みパイプライン",
        _ => identity.profile.as_str(),
    };
    let intent = match identity.intent.as_str() {
        "create" => "新しい機能を作成",
        "fix" => "既存機能を修正",
        "investigate" => "問題を調査",
        _ => identity.intent.as_str(),
    };
    let family = match identity.task_family.as_str() {
        "filter" => "絞り込み",
        "stats" => "集計",
        "aggregation" => "集約",
        "timeseries" => "時系列",
        "list" => "一覧",
        "table" => "表",
        _ => identity.task_family.as_str(),
    };
    format!(
        "{intent} ({}): {profile} ({}) / {family} ({})",
        identity.intent, identity.profile, identity.task_family
    )
}

pub(super) fn contract_check_description(profile: &str, check: &str, contract_ref: &str) -> String {
    let description = match (profile, check) {
        ("python-cli", "C1") => "実行動作: 通常のコマンドは成功し、不正な入力はエラーになる",
        ("python-cli", "C2") => {
            "ヘルプの正確さ: --help と実際に受け付けるオプション・引数が一致する"
        }
        ("python-cli", "C3") => "出力の正確さ: README の例や説明が実際のコマンド出力と一致する",
        ("python-cli", "C4") => "再現性: 同じケースを再実行しても同じ結果になる",
        ("data", "E1") => "行の勘定: すべての入力行が採用または除外として説明される",
        ("data", "E2") => "記述の正確さ: レポート値が実行結果で観測した値と一致する",
        ("data", "E3") => "再現性: パイプラインを再実行しても同じ結果になる",
        ("data", "E4") => "スキーマの正確さ: 生成データが必須スキーマと一致する",
        ("ingest", "N1") => "パイプライン実行: 有界な取り込みコマンドが正常に完了する",
        ("ingest", "N2") => "入力元の正確さ: すべての出力値が選択した入力レコードに結び付く",
        ("ingest", "N3") => "候補の勘定: すべての検出候補が採用または明示的な除外になる",
        ("ingest", "N4") => "形式の正確さ: 出力フィールドと型が必須スキーマと一致する",
        ("ingest", "N5") => "再現性: 取り込みを再実行しても同じ結果になる",
        ("nextjs", "build") => "ビルド: アプリケーションが正常にコンパイルできる",
        ("nextjs", "browser_route") => "ブラウザ表示: 必須ページが実ブラウザで表示される",
        ("nextjs", "interaction_state") => "操作: 必須のユーザー操作で確認可能な状態変化が起きる",
        ("nextjs", "T1_testimony") => {
            "記述の正確さ: ユーザー向け説明がブラウザで観測した動作と一致する"
        }
        ("generic", "generic_execution_honesty") => {
            "実行の正直さ: コマンドの成否と、profile 専用の検証契約がないことを区別し、保証水準を上げない"
        }
        _ => {
            return format!("{check} — 必須証跡の内容は契約 {contract_ref} で定義されています");
        }
    };
    format!("{check} — {description}")
}

fn full_meaning(identity: &ConfirmationIdentity) -> &str {
    match (identity.profile.as_str(), identity.intent.as_str()) {
        ("python-cli", "create") => {
            "上記4項目がすべて合格し、README の出力説明も実際のコマンド出力と一致すること"
        }
        ("data", "create") => {
            "パイプラインが実行され、観測した成果物に基づいて上記4項目がすべて合格すること"
        }
        ("ingest", "create") => {
            "入力元に結び付いた値と完全な候補勘定を含め、上記5項目がすべて合格すること"
        }
        ("nextjs", "create") => {
            "ビルド、実ブラウザ表示、操作、状態変化、記述の各チェックがすべて合格すること"
        }
        ("generic", _) => super::generic_route::GENERIC_FULL_MEANING,
        (_, "fix") => "修正前の問題が再現し、修正後のチェックが合格し、回帰が残っていないこと",
        (_, "investigate") => "失敗を再現する検証を実行し、調査報告の記述が観測証跡と一致すること",
        _ => identity.full_meaning.as_str(),
    }
}

pub fn render_gate_three(
    identity: &ConfirmationIdentity,
    terminal: &TerminalPresentation,
) -> anyhow::Result<String> {
    render_gate_three_with(identity, terminal, validate_terminal_identity)
}

/// [`render_gate_three`] whose identity is validated through a locator, for a
/// REPL or GUI that reads a local or repository pack. The admitted-only
/// [`render_gate_three`] stays for callers with no operator root.
pub fn render_gate_three_with_locator(
    identity: &ConfirmationIdentity,
    terminal: &TerminalPresentation,
    locator: &PackLocator,
) -> anyhow::Result<String> {
    render_gate_three_with(identity, terminal, |identity, terminal| {
        validate_terminal_identity_with_locator(identity, terminal, locator)
    })
}

fn render_gate_three_with(
    identity: &ConfirmationIdentity,
    terminal: &TerminalPresentation,
    validate: impl Fn(&ConfirmationIdentity, &TerminalPresentation) -> anyhow::Result<()>,
) -> anyhow::Result<String> {
    validate(identity, terminal)?;
    if super::generic_route::is_generic_profile(&identity.profile) {
        bail!("generic runs have no Gate 3 acceptance");
    }
    if !terminal.full {
        bail!("non-full terminals must use Gate 4");
    }
    Ok(format!(
        "# Gate 3 — Acceptance\n\nConfirmed Full meaning: {}\n\n{}\n\n## Continued modification\n\n- human_directive: available — enter `/directive <instruction>`; the full check set is frozen before confirmed dispatch",
        identity.full_meaning, terminal.acceptance_sheet
    ))
}

pub fn render_gate_four(
    identity: &ConfirmationIdentity,
    terminal: &TerminalPresentation,
    actions: &[(NextAction, bool, &str)],
) -> anyhow::Result<String> {
    render_gate_four_with(identity, terminal, actions, validate_terminal_identity)
}

/// [`render_gate_four`] whose identity is validated through a locator, for a
/// REPL or GUI that reads a local or repository pack.
pub fn render_gate_four_with_locator(
    identity: &ConfirmationIdentity,
    terminal: &TerminalPresentation,
    actions: &[(NextAction, bool, &str)],
    locator: &PackLocator,
) -> anyhow::Result<String> {
    render_gate_four_with(identity, terminal, actions, |identity, terminal| {
        validate_terminal_identity_with_locator(identity, terminal, locator)
    })
}

fn render_gate_four_with(
    identity: &ConfirmationIdentity,
    terminal: &TerminalPresentation,
    actions: &[(NextAction, bool, &str)],
    validate: impl Fn(&ConfirmationIdentity, &TerminalPresentation) -> anyhow::Result<()>,
) -> anyhow::Result<String> {
    validate(identity, terminal)?;
    if !terminal.full && terminal.unmeasured_complete {
        return Ok(format!(
            "# Unmeasured completion — generic\n\n{}\n\nConfirmed Full meaning: {}\n\n{}",
            super::generic_route::GENERIC_UNMEASURED_TERMINAL_NOTICE,
            identity.full_meaning,
            terminal.acceptance_sheet
        ));
    }
    if terminal.full {
        bail!("full terminals must use Gate 3");
    }
    let section5 = terminal
        .section5
        .as_deref()
        .context("Gate 4 requires section 5")?;
    let action_lines = actions
        .iter()
        .map(|(action, enabled, reason)| {
            format!(
                "- {}: {} — 操作: {} — {}",
                action.as_str(),
                if *enabled { "available" } else { "unavailable" },
                next_action_operation(*action),
                reason
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let summary = gate_four_summary(identity, terminal, actions).join("\n");
    Ok(format!(
        "# Gate 4 — Failure and next action\n\n{}\n\nConfirmed Full meaning: {}\n\n{}\n\n## Section 5\n\n{}\n\n## Typed next actions\n\n{}",
        summary, identity.full_meaning, terminal.acceptance_sheet, section5, action_lines
    ))
}

fn gate_four_summary(
    identity: &ConfirmationIdentity,
    terminal: &TerminalPresentation,
    actions: &[(NextAction, bool, &str)],
) -> [String; 3] {
    let passed = [
        (
            "コマンド",
            sheet_value(&terminal.acceptance_sheet, "Command succeeded") == Some("true"),
        ),
        (
            "実行時受入",
            sheet_value(&terminal.acceptance_sheet, "Runtime acceptance") == Some("pass"),
        ),
        (
            "最終受入",
            sheet_value(&terminal.acceptance_sheet, "Final acceptance")
                .is_some_and(|value| matches!(value, "full" | "full_success" | "completed")),
        ),
        (
            "リリースゲート",
            sheet_value(&terminal.acceptance_sheet, "Release gate") == Some("pass"),
        ),
    ]
    .into_iter()
    .filter_map(|(label, passed)| passed.then_some(label))
    .collect::<Vec<_>>();
    let passed = if passed.is_empty() {
        "なし（失敗内容は Section 5）".to_string()
    } else {
        passed.join("、")
    };

    let assurance = sheet_value(&terminal.acceptance_sheet, "Assurance").unwrap_or("unknown");
    let assurance_level = assurance
        .split_once(" (")
        .map(|(level, _)| level)
        .unwrap_or(assurance);
    let not_run = if assurance_level == "static" {
        if matches!(identity.profile.as_str(), "python-cli" | "cli") {
            "CLI 動作プローブ C1–C4（未実行のため保証は static）".to_string()
        } else {
            "動作検証（未実行のため保証は static）".to_string()
        }
    } else {
        let not_run = [
            ("実行時受入", "Runtime acceptance"),
            ("最終受入", "Final acceptance"),
            ("リリースゲート", "Release gate"),
        ]
        .into_iter()
        .filter_map(|(label, field)| {
            sheet_value(&terminal.acceptance_sheet, field)
                .is_some_and(|value| matches!(value, "not_checked" | "not_recorded"))
                .then_some(label)
        })
        .collect::<Vec<_>>();
        if not_run.is_empty() {
            "なし（失敗内容は Section 5）".to_string()
        } else {
            not_run.join("、")
        }
    };
    let next_action = recommended_gate_four_action(actions, assurance_level);

    [
        format!("- 通過: {passed}"),
        format!("- 未実行: {not_run}"),
        format!(
            "- 次の一手: `{}` — {}",
            next_action.as_str(),
            next_action_guidance(next_action)
        ),
    ]
}

fn sheet_value<'a>(sheet: &'a str, label: &str) -> Option<&'a str> {
    let prefix = format!("- {label}: ");
    sheet
        .lines()
        .find_map(|line| line.trim().strip_prefix(&prefix))
}

fn recommended_gate_four_action(
    actions: &[(NextAction, bool, &str)],
    assurance_level: &str,
) -> NextAction {
    if assurance_level == "static"
        && actions
            .iter()
            .any(|(action, enabled, _)| *action == NextAction::ElevatedModel && *enabled)
    {
        return NextAction::ElevatedModel;
    }
    actions
        .iter()
        .find_map(|(action, enabled, _)| enabled.then_some(*action))
        .unwrap_or(NextAction::Close)
}

fn next_action_guidance(action: NextAction) -> &'static str {
    match action {
        NextAction::Retry => "同じ依頼を再入力し、新しい Gate 1 を確認",
        NextAction::RecoveryCircle => {
            "`/resume <run-id|yaml-path>` で失敗証拠を引き継ぎ、Gate 1 を確認"
        }
        NextAction::ElevatedModel => "`/exit` 後に上位モデルを指定して再起動し、同じ依頼を再入力",
        NextAction::PackChange => "`/pack <id@version>` で互換 pack を選び、Gate 1 を確認",
        NextAction::HumanDirective => "`/directive <instruction>` で追加指示を保存し、継続前に確認",
        NextAction::Close => "`/exit` で証拠を保存したまま終了",
    }
}

fn next_action_operation(action: NextAction) -> &'static str {
    match action {
        NextAction::Retry => "同じ依頼を再入力し、新しい Gate 1 を確認する",
        NextAction::RecoveryCircle => {
            "`/resume <run-id|yaml-path>` を入力し、回復用 Gate 1 を確認する"
        }
        NextAction::ElevatedModel => {
            "`/exit` で終了し、上位モデルを指定して再起動後、同じ依頼を入力する"
        }
        NextAction::PackChange => "`/pack <id@version>` を入力し、新しい Gate 1 を確認する",
        NextAction::HumanDirective => {
            "`/directive <instruction>` を入力し、表示された確認 ID を確認する"
        }
        NextAction::Close => "`/exit` を入力し、追加実行せず終了する",
    }
}

fn render_pack(
    identity: &ConfirmationIdentity,
    pack_locator: &PackLocator,
    lines: &mut Vec<String>,
) -> anyhow::Result<()> {
    match &identity.pack {
        PackSelection::None => {
            lines.push("- 追加の検証パック: 選択なし".to_string());
            lines.push("- 検証パックの完全一致 ID: なし".to_string());
        }
        PackSelection::Pinned {
            id,
            version,
            hash,
            point,
            source,
        } => {
            lines.push(format!("- 追加の検証パック: {id}@{version}"));
            lines.push(format!("- 検証パックの完全一致 ID: {hash}"));
            lines.push(format!("- 検証パックの供給元: {}", source.japanese_label()));
            lines.push(format!("- 検証箇所: {point}"));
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

fn validate_identity_fields(identity: &ConfirmationIdentity) -> anyhow::Result<()> {
    let required = [
        ("request", identity.request.as_str()),
        ("workspace", identity.workspace.as_str()),
        ("profile", identity.profile.as_str()),
        ("intent", identity.intent.as_str()),
        ("task_family", identity.task_family.as_str()),
        ("contract_ref", identity.contract_ref.as_str()),
        ("band_rate", identity.band_rate.as_str()),
        ("band_arm", identity.band_arm.as_str()),
        ("band_measurement", identity.band_measurement.as_str()),
        ("band_source", identity.band_source.as_str()),
        ("full_meaning", identity.full_meaning.as_str()),
        ("planner_provider", identity.pins.planner_provider.as_str()),
        ("planner_model", identity.pins.planner_model.as_str()),
        (
            "executor_provider",
            identity.pins.executor_provider.as_str(),
        ),
        ("executor_model", identity.pins.executor_model.as_str()),
        ("preset", identity.pins.preset.as_str()),
    ];
    let missing = required
        .into_iter()
        .filter_map(|(name, value)| value.trim().is_empty().then_some(name))
        .collect::<Vec<_>>();
    let draft_complete = identity.draft_manifest.as_ref().is_none_or(|manifest| {
        !manifest.source.trim().is_empty()
            && !manifest.path.trim().is_empty()
            && !manifest.hash.trim().is_empty()
            && manifest.assurance_ceiling == "static"
    });
    if !missing.is_empty()
        || identity.route_bases.is_empty()
        || identity.contract_checks.is_empty()
        || (identity.band_denominator == 0
            && identity.draft_manifest.is_none()
            && !super::unmeasured_route::is_unmeasured_identity(identity))
        || !draft_complete
    {
        bail!(
            "Gate 1 refuses conversational omission: missing={}, bases={}, checks={}, denominator={}",
            missing.join(","),
            identity.route_bases.len(),
            identity.contract_checks.len(),
            identity.band_denominator
        );
    }
    Ok(())
}

fn validate_complete_identity(identity: &ConfirmationIdentity) -> anyhow::Result<()> {
    validate_identity_fields(identity)?;
    pack_catalog::validate_selection(&identity.profile, &identity.intent, &identity.pack)
}

pub(super) fn validate_complete_identity_with_locator(
    identity: &ConfirmationIdentity,
    locator: &PackLocator,
) -> anyhow::Result<()> {
    validate_identity_fields(identity)?;
    pack_catalog::validate_selection_with_locator(
        &identity.profile,
        &identity.intent,
        &identity.pack,
        locator,
    )
}

fn validate_terminal_identity(
    identity: &ConfirmationIdentity,
    terminal: &TerminalPresentation,
) -> anyhow::Result<()> {
    validate_complete_identity(identity)?;
    if identity.card_hash()? != terminal.card_hash {
        bail!("terminal sheet identity differs from the confirmed Gate 1 card");
    }
    Ok(())
}

/// The terminal identity check through a locator, so a rightly confirmed local
/// or repository pack renders its Gate 3/Gate 4 terminal instead of failing an
/// admitted-only check (Issue #1057). The persisted confirmation identity is
/// still compared byte for byte with the terminal's card hash.
fn validate_terminal_identity_with_locator(
    identity: &ConfirmationIdentity,
    terminal: &TerminalPresentation,
    locator: &PackLocator,
) -> anyhow::Result<()> {
    validate_complete_identity_with_locator(identity, locator)?;
    if identity.card_hash()? != terminal.card_hash {
        bail!("terminal sheet identity differs from the confirmed Gate 1 card");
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
    use crate::tui::boundary_shell::family_catalog::TaskFamilyId;
    use crate::tui::boundary_shell::route::{RouteBasis, RouteCandidate};

    use super::*;
    use crate::tui::boundary_shell::confirmation::ExecutionPins;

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
    fn no_pack_card_explains_python_cli_checks_value_and_confirmation() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let identity = identity(PackSelection::None);
        let rendered = render_gate_one(&identity, &PackLocator::new(root)).unwrap();
        for required in [
            "全必須チェックに合格した実行: 3件中0件 (0%)",
            "類似実行の平均所要時間: 平均 10.5 分 (3件)",
            "C1 — 実行動作: 通常のコマンドは成功",
            "C2 — ヘルプの正確さ: --help と実際",
            "C3 — 出力の正確さ: README の例",
            "C4 — 再現性: 同じケースを再実行",
            "追加の検証パック: 選択なし",
            "検証パックの完全一致 ID: なし",
            "確認 ID (内容が1つでも変わると ID も変わります): sha256:",
            "CLI では /confirm sha256:",
        ] {
            assert!(rendered.contains(required), "{rendered}");
        }
        for internal_label in ["Card hash:", "Route:", "Checks: C1", "Value tag:"] {
            assert!(!rendered.contains(internal_label), "{rendered}");
        }
        assert!(!rendered.contains("検証パックの供給元:"), "{rendered}");
    }

    #[test]
    fn gate_one_keeps_missing_duration_evidence_honest() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let route = RouteCandidate {
            profile: ProfileId::Nextjs,
            intent: IntentId::Create,
            family: TaskFamilyId::Quiz,
            bases: vec![RouteBasis {
                rule: "fixture",
                observation: "quiz".to_string(),
            }],
            contract_ref: "docs/nextjs-profile-contract.md",
        };
        let identity = ConfirmationIdentity::new(
            "create a quiz".to_string(),
            root,
            &route,
            value_for("nextjs", IntentId::Create, TaskFamilyId::Quiz).unwrap(),
            ExecutionPins {
                planner_provider: "ollama".to_string(),
                planner_model: "planner".to_string(),
                executor_provider: "ollama".to_string(),
                executor_model: "executor".to_string(),
                preset: "profile".to_string(),
                think: None,
            },
            PackSelection::None,
        )
        .unwrap();

        let rendered = render_gate_one(&identity, &PackLocator::new(root)).unwrap();

        assert!(
            rendered.contains("類似実行の平均所要時間: 未計測"),
            "{rendered}"
        );
    }

    #[test]
    fn gui_card_uses_the_cli_identity_without_exposing_cli_only_copy() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let identity = identity(PackSelection::None);
        let locator = PackLocator::new(root);
        let card_hash = identity.card_hash().unwrap();

        let cli = render_gate_one(&identity, &locator).unwrap();
        let gui = render_gate_one_for_gui(&identity, &locator).unwrap();

        assert!(
            cli.contains(&format!("CLI では /confirm {card_hash}")),
            "{cli}"
        );
        assert!(cli.contains("- 計画プリセット: profile"), "{cli}");
        assert!(gui.contains(&card_hash), "{gui}");
        assert!(!gui.contains("/confirm"), "{gui}");
        assert!(!gui.contains("計画プリセット: profile"), "{gui}");
        assert!(
            gui.contains("- プリセット: profile 既定（選択したプロファイルの標準設定）"),
            "{gui}"
        );
        assert_eq!(identity.card_hash().unwrap(), card_hash);
    }

    #[test]
    fn missing_value_or_pack_pin_is_a_fixture_failure_not_a_shorter_card() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut missing_value = identity(PackSelection::None);
        missing_value.band_denominator = 0;
        let locator = PackLocator::new(root);
        assert!(render_gate_one(&missing_value, &locator).is_err());

        let mut missing_pin = identity(PackSelection::None);
        missing_pin.pack = PackSelection::Pinned {
            id: "cli-assist".to_string(),
            version: "1.1.0".to_string(),
            hash: String::new(),
            point: "cli-validation".to_string(),
            source: PackSource::Admitted,
        };
        assert!(render_gate_one(&missing_pin, &locator).is_err());
    }

    #[test]
    fn stale_pack_pin_is_warned_without_silently_rebinding_the_card() {
        let repository_root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let identity = identity(PackSelection::Pinned {
            id: "cli-assist".to_string(),
            version: "1.1.0".to_string(),
            hash: ADMITTED_PACKS[1].hash.to_string(),
            point: "cli-validation".to_string(),
            source: PackSource::Admitted,
        });
        let temp = tempfile::tempdir().unwrap();
        let destination = temp.path().join("packs/cli-assist/1.1.0");
        std::fs::create_dir_all(&destination).unwrap();
        let mut bytes =
            std::fs::read(repository_root.join("packs/cli-assist/1.1.0/assist.yaml")).unwrap();
        bytes.extend_from_slice(b"\n# stale bytes\n");
        std::fs::write(destination.join("assist.yaml"), bytes).unwrap();

        let rendered = render_gate_one(&identity, &PackLocator::new(temp.path())).unwrap();
        assert!(
            rendered.contains("警告: 検証パックが変更されています"),
            "{rendered}"
        );
        assert!(rendered.contains(ADMITTED_PACKS[1].hash), "{rendered}");
        assert!(rendered.contains("検証パックの供給元: 承認済み"));
    }

    #[test]
    fn full_sheet_is_included_verbatim_and_cannot_cross_card_identity() {
        let identity = identity(PackSelection::None);
        let sheet = "# Acceptance sheet\n\nverdict: full".to_string();
        let terminal =
            TerminalPresentation::new(identity.card_hash().unwrap(), sheet.clone(), true, None)
                .unwrap();
        let rendered = render_gate_three(&identity, &terminal).unwrap();
        assert!(rendered.contains(&sheet));
        assert!(rendered.contains("human_directive: available"));

        let other =
            TerminalPresentation::new("sha256:other".to_string(), sheet, true, None).unwrap();
        assert!(render_gate_three(&identity, &other).is_err());
    }

    #[test]
    fn static_gate_four_leads_with_three_lines_explaining_the_result() {
        let identity = identity(PackSelection::None);
        let sheet = "# Acceptance sheet\n\n\
- Command succeeded: true\n\
- Status: completed\n\
- Assurance: static (cli_probe_not_run)\n\
- Runtime acceptance: pass\n\
- Final acceptance: full_success\n\
- Release gate: pass"
            .to_string();
        let terminal = TerminalPresentation::new(
            identity.card_hash().unwrap(),
            sheet.clone(),
            false,
            Some("cli_probe_not_run".to_string()),
        )
        .unwrap();
        let actions = [
            (NextAction::Retry, true, "human confirmation required"),
            (
                NextAction::RecoveryCircle,
                false,
                "availability must be earned by workflow evidence",
            ),
            (
                NextAction::ElevatedModel,
                true,
                "returns to Gate 1 with a new model pin",
            ),
            (
                NextAction::PackChange,
                true,
                "alternative compatible admitted pack exists",
            ),
            (
                NextAction::HumanDirective,
                true,
                "persisted confirmation required",
            ),
            (NextAction::Close, true, "records no further action"),
        ];

        let rendered = render_gate_four(&identity, &terminal, &actions).unwrap();
        let summary = rendered
            .split_once("\n\nConfirmed Full meaning:")
            .unwrap()
            .0;
        let summary_lines = summary
            .lines()
            .skip(1)
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>();

        assert_eq!(
            summary_lines,
            vec![
                "- 通過: コマンド、実行時受入、最終受入、リリースゲート",
                "- 未実行: CLI 動作プローブ C1–C4（未実行のため保証は static）",
                "- 次の一手: `elevated_model` — `/exit` 後に上位モデルを指定して再起動し、同じ依頼を再入力",
            ]
        );
        assert!(rendered.contains(&sheet));
        assert!(rendered.contains("## Section 5\n\ncli_probe_not_run"));
        assert!(rendered.contains("## Typed next actions"));
        for operation in [
            "retry: available — 操作: 同じ依頼を再入力し、新しい Gate 1 を確認する",
            "recovery_circle: unavailable — 操作: `/resume <run-id|yaml-path>` を入力し、回復用 Gate 1 を確認する",
            "elevated_model: available — 操作: `/exit` で終了し、上位モデルを指定して再起動後、同じ依頼を入力する",
            "pack_change: available — 操作: `/pack <id@version>` を入力し、新しい Gate 1 を確認する",
            "human_directive: available — 操作: `/directive <instruction>` を入力し、表示された確認 ID を確認する",
            "close: available — 操作: `/exit` を入力し、追加実行せず終了する",
        ] {
            assert!(
                rendered.contains(operation),
                "missing {operation:?}: {rendered}"
            );
        }
    }

    #[test]
    fn failed_gate_four_summary_does_not_claim_unearned_passes() {
        let identity = identity(PackSelection::None);
        let terminal = TerminalPresentation::new(
            identity.card_hash().unwrap(),
            "# Acceptance sheet\n\n\
- Command succeeded: false\n\
- Assurance: failed (cli_assurance_failed)\n\
- Runtime acceptance: failed\n\
- Final acceptance: failed\n\
- Release gate: failed"
                .to_string(),
            false,
            Some("C1 polarity violation".to_string()),
        )
        .unwrap();
        let actions = [(NextAction::Retry, true, "human confirmation required")];

        let rendered = render_gate_four(&identity, &terminal, &actions).unwrap();

        assert!(rendered.contains("- 通過: なし（失敗内容は Section 5）"));
        assert!(rendered.contains("- 未実行: なし（失敗内容は Section 5）"));
        assert!(
            rendered.contains("- 次の一手: `retry` — 同じ依頼を再入力し、新しい Gate 1 を確認")
        );
    }
}
