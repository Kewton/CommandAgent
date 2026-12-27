//! EN/JA copy for CLI Gate 1 confirmation cards.
//!
//! Persisted identities, card hashes, and `eval_events` records stay
//! locale-independent; only the reader-facing card text is selected here.

use crate::planner::pack::catalog::PackSource;
use crate::tools::allow_policy::{AllowTarget, ConfirmedScope};

use super::generic_route;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GateOneLocale {
    #[default]
    En,
    Ja,
}

pub(super) const DRAFT_BAND_ARM: &str = "draft / 未承認";
pub(super) const DRAFT_FULL_MEANING: &str =
    "manifest の全必須チェックに合格しても、未承認プロファイルの保証上限は static";
const UNMEASURED_VALUE: &str = "未計測";
const UNMEASURED_ROUTE_SUFFIX: &str = "=未計測";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileKind {
    PythonCli,
    Nextjs,
    Data,
    Ingest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckKind {
    PythonCliC1,
    PythonCliC2,
    PythonCliC3,
    PythonCliC4,
    DataE1,
    DataE2,
    DataE3,
    DataE4,
    IngestN1,
    IngestN2,
    IngestN3,
    IngestN4,
    IngestN5,
    NextjsBuild,
    NextjsBrowserRoute,
    NextjsInteractionState,
    NextjsT1Testimony,
    GenericExecutionHonesty,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FullMeaningKey {
    PythonCliCreate,
    DataCreate,
    IngestCreate,
    NextjsCreate,
    NextjsStaticPage,
    Fix,
    Investigate,
}

#[derive(Debug, Clone, Copy)]
pub struct GateOneCopy {
    pub title: &'static str,
    pub compact_title: &'static str,
    pub section_run: &'static str,
    pub section_required_checks: &'static str,
    pub section_similar_runs: &'static str,
    pub section_file_access: &'static str,
    pub section_models_and_presets: &'static str,
    pub section_confirmation: &'static str,
    pub request_heading: &'static str,
    pub work_heading: &'static str,
    pub route_basis_heading: &'static str,
    pub contract_ref_heading: &'static str,
    pub profile_heading: &'static str,
    pub manifest_heading: &'static str,
    pub overlay_heading: &'static str,
    pub scope_heading: &'static str,
    pub planner_model_heading: &'static str,
    pub executor_model_heading: &'static str,
    pub planner_preset_heading: &'static str,
    pub preset_heading: &'static str,
    pub ollama_thinking_heading: &'static str,
    pub openai_compatible_base_url_heading: &'static str,
    pub openai_compatible_context_budget_heading: &'static str,
    pub recovery_limit_heading: &'static str,
    pub total_plan_limit_heading: &'static str,
    pub time_cost_heading: &'static str,
    pub additional_pack_heading: &'static str,
    pub pack_exact_id_heading: &'static str,
    pub pack_source_heading: &'static str,
    pub pack_point_heading: &'static str,
    pub pack_status_heading: &'static str,
    pub warning_heading: &'static str,
    pub other_packs_heading: &'static str,
    pub passed_runs_heading: &'static str,
    pub comparison_heading: &'static str,
    pub duration_heading: &'static str,
    pub evidence_heading: &'static str,
    pub passing_condition_heading: &'static str,
    pub confirmation_id_heading: &'static str,
    pub compact_check_heading: &'static str,
    pub compact_confirm_prompt: &'static str,
    pub proposal_notice: &'static str,
    pub confirm_without_cli: &'static str,
    pub none_selected: &'static str,
    pub none: &'static str,
    pub unmeasured: &'static str,
}

const EN: GateOneCopy = GateOneCopy {
    title: "# Gate 1 — Confirmation before execution",
    compact_title: "# Gate 1 — Confirmation before execution (summary)",
    section_run: "## What will run",
    section_required_checks: "## Required checks",
    section_similar_runs: "## Similar run results",
    section_file_access: "## File access",
    section_models_and_presets: "## Models and presets",
    section_confirmation: "## Confirmation",
    request_heading: "- Request: ",
    work_heading: "- Work: ",
    route_basis_heading: "- Basis for this route: ",
    contract_ref_heading: "- Contract reference: ",
    profile_heading: "- Profile: ",
    manifest_heading: "- manifest: ",
    overlay_heading: "- overlay: ",
    scope_heading: "- Writable scope: ",
    planner_model_heading: "- Planner model: ",
    executor_model_heading: "- Executor model: ",
    planner_preset_heading: "- Planner preset: ",
    preset_heading: "- Preset: ",
    ollama_thinking_heading: "- Ollama thinking: ",
    openai_compatible_base_url_heading: "- OpenAI-compatible base URL: ",
    openai_compatible_context_budget_heading: "- Context budget: ",
    recovery_limit_heading: "- Recovery Plan auto-run limit: ",
    total_plan_limit_heading: "- Plan execution total limit: ",
    time_cost_heading: "- Time/cost budget guide: ",
    additional_pack_heading: "- Additional verification pack: ",
    pack_exact_id_heading: "- Exact verification pack ID: ",
    pack_source_heading: "- Verification pack source: ",
    pack_point_heading: "- Verification point: ",
    pack_status_heading: "- Verification pack status: ",
    warning_heading: "- Warning: ",
    other_packs_heading: "- Other available verification packs: ",
    passed_runs_heading: "- Runs that passed all required checks: ",
    comparison_heading: "- Comparison: ",
    duration_heading: "- Average duration of similar runs: ",
    evidence_heading: "- Evidence reference: ",
    passing_condition_heading: "- Passing condition: ",
    confirmation_id_heading: "- Confirmation ID (changes if any content changes): ",
    compact_check_heading: "- Required check: ",
    compact_confirm_prompt: "- Confirm: [y] run / [n] cancel / [/detail] details",
    proposal_notice: "This is a proposal, not an execution result.",
    confirm_without_cli: "Before executing, confirm content that exactly matches this ID.",
    none_selected: "none",
    none: "none",
    unmeasured: "unmeasured",
};

const JA: GateOneCopy = GateOneCopy {
    title: "# Gate 1 — 実行前の確認",
    compact_title: "# Gate 1 — 実行前の確認（概要）",
    section_run: "## 実行する内容",
    section_required_checks: "## 必須チェック",
    section_similar_runs: "## 類似実行の結果",
    section_file_access: "## ファイルへのアクセス",
    section_models_and_presets: "## モデルとプリセット",
    section_confirmation: "## 確認",
    request_heading: "- 依頼: ",
    work_heading: "- 作業内容: ",
    route_basis_heading: "- この作業として判定した根拠: ",
    contract_ref_heading: "- 契約の参照先: ",
    profile_heading: "- プロファイル: ",
    manifest_heading: "- manifest: ",
    overlay_heading: "- overlay: ",
    scope_heading: "- 変更可能な範囲: ",
    planner_model_heading: "- 計画モデル: ",
    executor_model_heading: "- 実行モデル: ",
    planner_preset_heading: "- 計画プリセット: ",
    preset_heading: "- プリセット: ",
    ollama_thinking_heading: "- Ollama thinking: ",
    openai_compatible_base_url_heading: "- OpenAI-compatible base URL: ",
    openai_compatible_context_budget_heading: "- Context budget: ",
    recovery_limit_heading: "- Recovery Plan 自動実行上限: ",
    total_plan_limit_heading: "- Plan 実行総数の上限: ",
    time_cost_heading: "- 時間・コストの上限目安: ",
    additional_pack_heading: "- 追加の検証パック: ",
    pack_exact_id_heading: "- 検証パックの完全一致 ID: ",
    pack_source_heading: "- 検証パックの供給元: ",
    pack_point_heading: "- 検証箇所: ",
    pack_status_heading: "- 検証パックの状態: ",
    warning_heading: "- 警告: ",
    other_packs_heading: "- ほかに利用可能な検証パック: ",
    passed_runs_heading: "- 全必須チェックに合格した実行: ",
    comparison_heading: "- 比較対象: ",
    duration_heading: "- 類似実行の平均所要時間: ",
    evidence_heading: "- 証跡の参照先: ",
    passing_condition_heading: "- 合格の条件: ",
    confirmation_id_heading: "- 確認 ID (内容が1つでも変わると ID も変わります): ",
    compact_check_heading: "- 必須チェック: ",
    compact_confirm_prompt: "- 確認: [y] 実行 / [n] キャンセル / [/detail] 詳細表示",
    proposal_notice: "これは提案であり、実行結果ではありません。",
    confirm_without_cli: "実行前にこの ID と完全一致する内容を確認してください。",
    none_selected: "選択なし",
    none: "なし",
    unmeasured: "未計測",
};

const JA_FIELD_HEADINGS: &[&str] = &["- 依頼: "];

const JA_BOUNDARY_HEADINGS: &[&str] = &[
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
    "- OpenAI-compatible base URL: ",
    "- Context budget: ",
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

const EN_FIELD_HEADINGS: &[&str] = &["- Request: "];

const EN_BOUNDARY_HEADINGS: &[&str] = &[
    "# Gate 1 — Confirmation before execution",
    "## What will run",
    "- Profile: ",
    "- manifest: ",
    "- overlay: ",
    "- Work: ",
    "- Basis for this route: ",
    "- Contract reference: ",
    "## Required checks",
    "## Similar run results",
    "- Runs that passed all required checks: ",
    "- Comparison: ",
    "- Average duration of similar runs: ",
    "- Evidence reference: ",
    "- Passing condition: ",
    "## File access",
    "- Writable scope: ",
    "## Models and presets",
    "- Planner model: ",
    "- Executor model: ",
    "- Planner preset: ",
    "- Preset: ",
    "- Ollama thinking: ",
    "- OpenAI-compatible base URL: ",
    "- Context budget: ",
    "- Recovery Plan auto-run limit: ",
    "- Plan execution total limit: ",
    "- Time/cost budget guide: ",
    "- Additional verification pack: ",
    "- Exact verification pack ID: ",
    "- Verification pack source: ",
    "- Verification point: ",
    "- Verification pack status: ",
    "- Warning: ",
    "- Other available verification packs: ",
    "## Confirmation",
    "- Confirmation ID (changes if any content changes): ",
    "This is a proposal, not an execution result.",
    "Before executing, confirm content that exactly matches this ID.",
];

impl GateOneLocale {
    pub fn from_config_value(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "en" => Some(Self::En),
            "ja" => Some(Self::Ja),
            _ => None,
        }
    }

    pub fn from_locale_tag(tag: &str) -> Self {
        let tag = tag.trim().to_ascii_lowercase().replace('-', "_");
        if tag.starts_with("ja") {
            Self::Ja
        } else {
            Self::En
        }
    }

    /// Precedence: CLI flag > top-level config key >
    /// `LC_ALL`/`LC_MESSAGES`/`LANG` > `en`.
    /// Environment values are injected so tests can measure them without
    /// mutating the process environment.
    pub fn resolve(
        cli: Option<Self>,
        config: Option<Self>,
        lc_all: Option<&str>,
        lc_messages: Option<&str>,
        lang: Option<&str>,
    ) -> Self {
        if let Some(locale) = cli.or(config) {
            return locale;
        }
        [lc_all, lc_messages, lang]
            .into_iter()
            .flatten()
            .map(str::trim)
            .find(|value| !value.is_empty())
            .map(Self::from_locale_tag)
            .unwrap_or(Self::En)
    }

    pub fn copy(self) -> &'static GateOneCopy {
        match self {
            Self::En => &EN,
            Self::Ja => &JA,
        }
    }

    pub fn field_headings(self) -> &'static [&'static str] {
        match self {
            Self::En => EN_FIELD_HEADINGS,
            Self::Ja => JA_FIELD_HEADINGS,
        }
    }

    pub fn boundary_headings(self) -> &'static [&'static str] {
        match self {
            Self::En => EN_BOUNDARY_HEADINGS,
            Self::Ja => JA_BOUNDARY_HEADINGS,
        }
    }

    pub fn cli_confirm_line(self, card_hash: &str) -> String {
        match self {
            Self::En => format!(
                "Before executing, confirm content that exactly matches this ID. In the CLI, use /confirm {card_hash}."
            ),
            Self::Ja => format!(
                "実行前にこの ID と完全一致する内容を確認してください。CLI では /confirm {card_hash} を使用します。"
            ),
        }
    }

    /// The granted scope of one confirmed run, from the shared effective-scope
    /// function, as a short phrase cards can embed.
    pub fn granted_scope_summary(self, scope: &ConfirmedScope) -> String {
        match scope {
            ConfirmedScope::All => match self {
                Self::En => "all tools (--yes)".to_string(),
                Self::Ja => "すべてのツール（--yes）".to_string(),
            },
            ConfirmedScope::Targets(targets) => {
                if targets.is_empty() {
                    return match self {
                        Self::En => "no tools; other commands are refused".to_string(),
                        Self::Ja => "なし。その他のコマンドは拒否されます".to_string(),
                    };
                }
                let names = [
                    AllowTarget::Read,
                    AllowTarget::Write,
                    AllowTarget::BashVerify,
                ]
                .into_iter()
                .filter(|target| targets.contains(target))
                .map(|target| match target {
                    AllowTarget::Read => "read".to_string(),
                    AllowTarget::Write => "write".to_string(),
                    AllowTarget::BashVerify => match self {
                        Self::En => "verification commands (bash:verify)".to_string(),
                        Self::Ja => "検証コマンド（bash:verify）".to_string(),
                    },
                })
                .collect::<Vec<_>>()
                .join(", ");
                match self {
                    Self::En => format!("{names}; other commands are refused"),
                    Self::Ja => format!("{names}。その他のコマンドは拒否されます"),
                }
            }
        }
    }

    /// The one-line granted-scope statement for a confirmation card.
    pub fn granted_scope_line(self, scope: &ConfirmedScope) -> String {
        let heading = match self {
            Self::En => "- Granted scope (this confirmed run only): ",
            Self::Ja => "- 許可される範囲（この確認済み実行のみ）: ",
        };
        format!("{heading}{}", self.granted_scope_summary(scope))
    }

    pub fn passed_runs_line(self, denominator: u16, full: u16, rate: &str) -> String {
        let copy = self.copy();
        match self {
            Self::En => format!(
                "{}{} of {} ({})",
                copy.passed_runs_heading, full, denominator, rate
            ),
            Self::Ja => format!(
                "{}{}件中{}件 ({})",
                copy.passed_runs_heading, denominator, full, rate
            ),
        }
    }

    pub fn comparison_line(self, arm: &str, measurement: &str) -> String {
        let copy = self.copy();
        match self {
            Self::En => format!(
                "{}{arm}; evidence up to {measurement}",
                copy.comparison_heading
            ),
            Self::Ja => format!("{}{arm}; {measurement} までの証跡", copy.comparison_heading),
        }
    }

    pub fn duration_line(self, estimate: Option<(f64, u16)>) -> String {
        let copy = self.copy();
        match estimate {
            Some((average_minutes, sample_count)) => match self {
                Self::En => format!(
                    "{}average {:.1} min ({} runs)",
                    copy.duration_heading, average_minutes, sample_count
                ),
                Self::Ja => format!(
                    "{}平均 {:.1} 分 ({}件)",
                    copy.duration_heading, average_minutes, sample_count
                ),
            },
            None => format!("{}{}", copy.duration_heading, copy.unmeasured),
        }
    }

    pub fn recovery_limit_line(self, runs: u8) -> String {
        let copy = self.copy();
        match self {
            Self::En => format!(
                "{}{} runs (excluding the initial run)",
                copy.recovery_limit_heading, runs
            ),
            Self::Ja => format!(
                "{}{} 回（初回実行を除く）",
                copy.recovery_limit_heading, runs
            ),
        }
    }

    pub fn total_plan_limit_line(self, total: u16, recovery_runs: u8) -> String {
        let copy = self.copy();
        match self {
            Self::En => format!(
                "{}{} runs (1 initial + {} Recovery)",
                copy.total_plan_limit_heading, total, recovery_runs
            ),
            Self::Ja => format!(
                "{}{} 回（初回 1 回 + Recovery {} 回）",
                copy.total_plan_limit_heading, total, recovery_runs
            ),
        }
    }

    pub fn time_cost_line(self, factor: u16) -> String {
        let copy = self.copy();
        match self {
            Self::En => format!(
                "{}at most {}x a single Plan execution",
                copy.time_cost_heading, factor
            ),
            Self::Ja => format!(
                "{}単一 Plan 実行の最大 {} 倍",
                copy.time_cost_heading, factor
            ),
        }
    }

    pub fn other_packs_line(self, alternatives: &[String]) -> String {
        let copy = self.copy();
        if alternatives.is_empty() {
            format!("{}{}", copy.other_packs_heading, copy.none)
        } else {
            format!("{}{}", copy.other_packs_heading, alternatives.join("; "))
        }
    }

    pub fn profile_draft_line(self, profile: &str, assurance_ceiling: &str) -> String {
        let copy = self.copy();
        match self {
            Self::En => format!(
                "{}{profile} (draft / unapproved / assurance ceiling {assurance_ceiling})",
                copy.profile_heading
            ),
            Self::Ja => format!(
                "{}{}（draft / 未承認 / 保証上限 {}）",
                copy.profile_heading, profile, assurance_ceiling
            ),
        }
    }

    pub fn profile_generic_line(self, profile: &str) -> String {
        let copy = self.copy();
        match self {
            Self::En => format!("{}{profile} (unmeasured)", copy.profile_heading),
            Self::Ja => format!("{}{}（未計測）", copy.profile_heading, profile),
        }
    }

    pub fn profile_generic_compact_line(self, profile: &str) -> String {
        let copy = self.copy();
        match self {
            Self::En => format!("{}{profile} / unmeasured", copy.profile_heading),
            Self::Ja => format!("{}{} / 未計測", copy.profile_heading, profile),
        }
    }

    pub fn overlay_line(self, profile: &str, base: &str, source: &str, hash: &str) -> String {
        let copy = self.copy();
        match self {
            Self::En => format!(
                "{}{profile} / base: {base} (admitted) / source: {source} / {hash}",
                copy.overlay_heading
            ),
            Self::Ja => format!(
                "{}{} / base: {}（admitted） / source: {} / {}",
                copy.overlay_heading, profile, base, source, hash
            ),
        }
    }

    pub fn preset_default_line(self, preset: &str) -> String {
        let copy = self.copy();
        match self {
            Self::En => format!(
                "{}{preset} default (standard setting for the selected profile)",
                copy.preset_heading
            ),
            Self::Ja => format!(
                "{}{} 既定（選択したプロファイルの標準設定）",
                copy.preset_heading, preset
            ),
        }
    }

    pub fn pack_changed_warning_line(self, confirmed: &str, current: &str) -> String {
        let copy = self.copy();
        match self {
            Self::En => format!(
                "{}verification pack changed (confirmed {confirmed}, current {current})",
                copy.warning_heading
            ),
            Self::Ja => format!(
                "{}検証パックが変更されています (確認済み {}, 現在 {})",
                copy.warning_heading, confirmed, current
            ),
        }
    }

    pub fn pack_consistent_line(self) -> String {
        let copy = self.copy();
        match self {
            Self::En => format!("{}byte-identical", copy.pack_status_heading),
            Self::Ja => format!("{}バイト単位で一致", copy.pack_status_heading),
        }
    }

    pub fn pack_source_label(self, source: PackSource) -> &'static str {
        match self {
            Self::Ja => source.japanese_label(),
            Self::En => match source {
                PackSource::Admitted => "admitted",
                PackSource::Repository => "repository (unadmitted)",
                PackSource::Local => "local (unadmitted, unmeasured)",
            },
        }
    }

    pub fn profile_label(kind: ProfileKind) -> (&'static str, &'static str) {
        match kind {
            ProfileKind::PythonCli => ("Python CLI ツール", "Python CLI tool"),
            ProfileKind::Nextjs => ("Web アプリ", "Web app"),
            ProfileKind::Data => ("データ処理パイプライン", "Data processing pipeline"),
            ProfileKind::Ingest => ("データ取り込みパイプライン", "Data ingestion pipeline"),
        }
    }

    pub fn profile_text(self, kind: ProfileKind) -> &'static str {
        let (ja, en) = Self::profile_label(kind);
        match self {
            Self::En => en,
            Self::Ja => ja,
        }
    }

    pub fn intent_text(self, intent: &str) -> Option<&'static str> {
        let pair = match intent {
            "create" => Some(("新しい機能を作成", "Create a new feature")),
            "fix" => Some(("既存機能を修正", "Modify existing functionality")),
            "investigate" => Some(("問題を調査", "Investigate a problem")),
            _ => None,
        };
        pair.map(|(ja, en)| match self {
            Self::En => en,
            Self::Ja => ja,
        })
    }

    pub fn family_text(self, family: &str) -> Option<&'static str> {
        let pair = match family {
            "filter" => Some(("絞り込み", "Filtering")),
            "stats" => Some(("集計", "Statistics")),
            "aggregation" => Some(("集約", "Aggregation")),
            "timeseries" => Some(("時系列", "Time series")),
            "list" => Some(("一覧", "Listing")),
            "table" => Some(("表", "Table")),
            _ => None,
        };
        pair.map(|(ja, en)| match self {
            Self::En => en,
            Self::Ja => ja,
        })
    }

    pub fn check_description(self, kind: CheckKind) -> &'static str {
        let pair = match kind {
            CheckKind::PythonCliC1 => (
                "実行動作: 通常のコマンドは成功し、不正な入力はエラーになる",
                "Behavior: normal commands succeed and invalid input returns an error",
            ),
            CheckKind::PythonCliC2 => (
                "ヘルプの正確さ: --help と実際に受け付けるオプション・引数が一致する",
                "Help accuracy: --help matches the options and arguments actually accepted",
            ),
            CheckKind::PythonCliC3 => (
                "出力の正確さ: README の例や説明が実際のコマンド出力と一致する",
                "Output accuracy: README examples and descriptions match actual command output",
            ),
            CheckKind::PythonCliC4 => (
                "再現性: 同じケースを再実行しても同じ結果になる",
                "Reproducibility: rerunning the same case produces the same result",
            ),
            CheckKind::DataE1 => (
                "行の勘定: すべての入力行が採用または除外として説明される",
                "Row accounting: every input row is accounted for as included or excluded",
            ),
            CheckKind::DataE2 => (
                "記述の正確さ: レポート値が実行結果で観測した値と一致する",
                "Description accuracy: reported values match values observed in execution results",
            ),
            CheckKind::DataE3 => (
                "再現性: パイプラインを再実行しても同じ結果になる",
                "Reproducibility: rerunning the pipeline produces the same result",
            ),
            CheckKind::DataE4 => (
                "スキーマの正確さ: 生成データが必須スキーマと一致する",
                "Schema accuracy: generated data matches the required schema",
            ),
            CheckKind::IngestN1 => (
                "パイプライン実行: 有界な取り込みコマンドが正常に完了する",
                "Pipeline execution: the bounded ingest command completes successfully",
            ),
            CheckKind::IngestN2 => (
                "入力元の正確さ: すべての出力値が選択した入力レコードに結び付く",
                "Input source accuracy: every output value is tied to the selected input record",
            ),
            CheckKind::IngestN3 => (
                "候補の勘定: すべての検出候補が採用または明示的な除外になる",
                "Candidate accounting: every detected candidate is included or explicitly excluded",
            ),
            CheckKind::IngestN4 => (
                "形式の正確さ: 出力フィールドと型が必須スキーマと一致する",
                "Format accuracy: output fields and types match the required schema",
            ),
            CheckKind::IngestN5 => (
                "再現性: 取り込みを再実行しても同じ結果になる",
                "Reproducibility: rerunning ingest produces the same result",
            ),
            CheckKind::NextjsBuild => (
                "ビルド: アプリケーションが正常にコンパイルできる（/plan-run は最後にもう一度ビルドを実行し、最大約2分かかります）",
                "Build: the application compiles successfully (/plan-run runs the build once more at the end, up to about 2 minutes)",
            ),
            CheckKind::NextjsBrowserRoute => (
                "ブラウザ表示: 必須ページが実ブラウザで表示される",
                "Browser display: required pages render in a real browser",
            ),
            CheckKind::NextjsInteractionState => (
                "操作: 必須のユーザー操作で確認可能な状態変化が起きる",
                "Interaction: required user actions cause observable state changes",
            ),
            CheckKind::NextjsT1Testimony => (
                "記述の正確さ: ユーザー向け説明がブラウザで観測した動作と一致する",
                "Description accuracy: user-facing description matches browser-observed behavior",
            ),
            CheckKind::GenericExecutionHonesty => (
                "実行の正直さ: コマンドの成否と、profile 専用の検証契約がないことを区別し、保証水準を上げない",
                "Execution honesty: distinguish command success from the absence of a profile-specific verification contract, and do not raise assurance",
            ),
        };
        match self {
            Self::En => pair.1,
            Self::Ja => pair.0,
        }
    }

    pub fn unknown_check_description(self, check: &str, contract_ref: &str) -> String {
        match self {
            Self::En => {
                format!("{check} — required evidence is defined in contract {contract_ref}")
            }
            Self::Ja => format!("{check} — 必須証跡の内容は契約 {contract_ref} で定義されています"),
        }
    }

    pub fn full_meaning_text(self, key: FullMeaningKey) -> &'static str {
        let pair = match key {
            FullMeaningKey::PythonCliCreate => (
                "上記4項目がすべて合格し、README の出力説明も実際のコマンド出力と一致すること",
                "All four checks above pass, and the README's output description matches the actual command output",
            ),
            FullMeaningKey::DataCreate => (
                "パイプラインが実行され、観測した成果物に基づいて上記4項目がすべて合格すること",
                "The pipeline runs and all four checks above pass for the observed artifacts",
            ),
            FullMeaningKey::IngestCreate => (
                "入力元に結び付いた値と完全な候補勘定を含め、上記5項目がすべて合格すること",
                "All five checks above pass, including values tied to the input source and a complete candidate accounting",
            ),
            FullMeaningKey::NextjsCreate => (
                "ビルド、実ブラウザ表示、操作状態変化、記述の各チェックがすべて合格すること（/plan-run は最後にもう一度ビルドを実行し、最大約2分かかります）",
                "Build, real-browser route display, interaction state change, and description checks all pass; /plan-run runs the build once more at the end (up to about 2 minutes)",
            ),
            FullMeaningKey::NextjsStaticPage => (
                "ビルド、実ブラウザ表示、記述の各チェックがすべて合格すること（この静的な依頼では操作状態チェックは不要。開いた画面に操作要素があれば partial のまま。通信が終わらないため確かめていない場合も partial のまま。/plan-run は最後にもう一度ビルドを実行し、最大約2分かかります）",
                "Build, real-browser display, and description checks all pass; interaction state is not required for this static request (an opened screen with interactive elements stays partial; not verified because network activity did not finish stays partial); /plan-run runs the build once more at the end (up to about 2 minutes)",
            ),
            FullMeaningKey::Fix => (
                "修正前の問題が再現し、修正後のチェックが合格し、回帰が残っていないこと",
                "The original problem reproduces before the fix, checks pass after the fix, and no regressions remain",
            ),
            FullMeaningKey::Investigate => (
                "失敗を再現する検証を実行し、調査報告の記述が観測証跡と一致すること",
                "Verification reproducing the failure runs and the investigation report matches observed evidence",
            ),
        };
        match self {
            Self::En => pair.1,
            Self::Ja => pair.0,
        }
    }

    pub fn declared_verify_line(self, command: &str) -> String {
        match self {
            Self::En => format!("- User-declared verification command: {command}"),
            Self::Ja => format!("- ユーザー宣言の検証コマンド: {command}"),
        }
    }

    pub fn suppressed_profile_line(self, profile: &str) -> String {
        match self {
            Self::En => format!(
                "- Suppressed profile inference: {profile} (that profile's checks are not run)"
            ),
            Self::Ja => format!(
                "- 抑制されたプロファイル推論: {profile}（このプロファイルのチェックは実行されません）"
            ),
        }
    }

    pub fn declared_full_meaning(self) -> &'static str {
        match self {
            Self::En => "the declared command passed on the final tree",
            Self::Ja => "宣言したコマンドが最終ツリーで合格していること",
        }
    }

    pub fn contract_added_check_reason(self) -> &'static str {
        match self {
            Self::En => "check added by the contract's requirements",
            Self::Ja => "契約の求めで増えた確かめ",
        }
    }

    pub fn static_interaction_omitted_line(self) -> &'static str {
        match self {
            Self::En => {
                "interaction_state omitted: the request is exactly one of the final closed static shapes; an opened screen with any interactive element keeps it required (partial)"
            }
            Self::Ja => {
                "interaction_state を省略: 依頼が最終的な閉じた静的形のいずれかと完全一致しています。開いた画面に操作要素があれば interaction_state は必須のまま（partial）です"
            }
        }
    }

    pub fn generic_gate_one_notice(self) -> &'static str {
        match self {
            Self::En => {
                "Generic profile (unmeasured) has no profile-specific automatic acceptance contract"
            }
            Self::Ja => generic_route::GENERIC_GATE_ONE_NOTICE,
        }
    }

    pub fn generic_full_meaning(self) -> &'static str {
        match self {
            Self::En => {
                "Without a profile-specific acceptance contract, assurance stays unverified/static even when commands succeed"
            }
            Self::Ja => generic_route::GENERIC_FULL_MEANING,
        }
    }

    pub fn generic_unmeasured_terminal_notice(self) -> &'static str {
        match self {
            Self::En => {
                "Execution complete (generic / no dedicated verification contract, assurance level: unverified/static)"
            }
            Self::Ja => generic_route::GENERIC_UNMEASURED_TERMINAL_NOTICE,
        }
    }

    pub fn draft_full_meaning(self) -> &'static str {
        match self {
            Self::En => {
                "Even when all required manifest checks pass, an unapproved profile's assurance ceiling remains static"
            }
            Self::Ja => DRAFT_FULL_MEANING,
        }
    }

    pub fn display_value(self, value: &str) -> String {
        match self {
            Self::En if value == UNMEASURED_VALUE => self.copy().unmeasured.to_string(),
            Self::En if value == DRAFT_BAND_ARM => "draft / unapproved".to_string(),
            Self::En => match value.strip_suffix(UNMEASURED_ROUTE_SUFFIX) {
                Some(prefix) => format!("{prefix}=unmeasured"),
                None => value.to_string(),
            },
            Self::Ja => value.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precedence_is_cli_then_config_then_environment_then_english_default() {
        let ja = Some("ja_JP.UTF-8");
        assert_eq!(
            GateOneLocale::resolve(Some(GateOneLocale::En), Some(GateOneLocale::Ja), ja, ja, ja),
            GateOneLocale::En
        );
        assert_eq!(
            GateOneLocale::resolve(None, Some(GateOneLocale::En), ja, ja, ja),
            GateOneLocale::En
        );
        assert_eq!(
            GateOneLocale::resolve(None, None, Some("en_US.UTF-8"), ja, ja),
            GateOneLocale::En
        );
        assert_eq!(
            GateOneLocale::resolve(None, None, None, None, Some("en_US.UTF-8")),
            GateOneLocale::En
        );
        assert_eq!(
            GateOneLocale::resolve(None, None, None, None, None),
            GateOneLocale::En
        );
        assert_eq!(
            GateOneLocale::resolve(None, None, Some("C"), Some("ja_JP.UTF-8"), ja),
            GateOneLocale::En
        );
        assert_eq!(
            GateOneLocale::resolve(None, None, Some("POSIX"), None, None),
            GateOneLocale::En
        );
        assert_eq!(
            GateOneLocale::resolve(None, None, ja, None, None),
            GateOneLocale::Ja
        );
    }

    #[test]
    fn only_ja_locales_select_japanese() {
        for tag in ["ja", "ja_JP.UTF-8", " JA-jp.UTF-8 ", "ja_JP.utf8"] {
            assert_eq!(
                GateOneLocale::from_locale_tag(tag),
                GateOneLocale::Ja,
                "{tag}"
            );
        }
        for tag in ["", "C", "POSIX", "C.UTF-8", "en_US.UTF-8", "fr_FR.UTF-8"] {
            assert_eq!(
                GateOneLocale::from_locale_tag(tag),
                GateOneLocale::En,
                "{tag}"
            );
        }
    }

    #[test]
    fn c_utf8_and_lc_messages_follow_the_environment_order() {
        let ja = Some("ja_JP.UTF-8");
        assert_eq!(
            GateOneLocale::resolve(None, None, Some("C.UTF-8"), None, None),
            GateOneLocale::En
        );
        assert_eq!(
            GateOneLocale::resolve(None, None, Some("C.UTF-8"), ja, ja),
            GateOneLocale::En
        );
        assert_eq!(
            GateOneLocale::resolve(None, None, None, ja, Some("en_US.UTF-8")),
            GateOneLocale::Ja
        );
        assert_eq!(
            GateOneLocale::resolve(None, None, Some("  "), ja, Some("en_US.UTF-8")),
            GateOneLocale::Ja
        );
        assert_eq!(
            GateOneLocale::resolve(None, None, None, Some("  "), ja),
            GateOneLocale::Ja
        );
        assert_eq!(
            GateOneLocale::resolve(None, None, Some("C"), ja, ja),
            GateOneLocale::En
        );
    }

    #[test]
    fn explicit_english_overrides_a_japanese_locale_environment() {
        let ja = Some("ja_JP.UTF-8");
        assert_eq!(
            GateOneLocale::resolve(Some(GateOneLocale::En), None, ja, ja, ja),
            GateOneLocale::En
        );
        assert_eq!(
            GateOneLocale::resolve(None, Some(GateOneLocale::En), ja, ja, ja),
            GateOneLocale::En
        );
        assert_eq!(
            GateOneLocale::resolve(Some(GateOneLocale::Ja), None, Some("C"), None, None),
            GateOneLocale::Ja
        );
    }

    #[test]
    fn config_value_is_closed_to_en_and_ja() {
        assert_eq!(
            GateOneLocale::from_config_value("en"),
            Some(GateOneLocale::En)
        );
        assert_eq!(
            GateOneLocale::from_config_value("JA"),
            Some(GateOneLocale::Ja)
        );
        assert_eq!(GateOneLocale::from_config_value("fr"), None);
    }

    #[test]
    fn empty_lc_all_falls_back_to_lang_for_english_detection() {
        assert_eq!(
            GateOneLocale::resolve(None, None, Some(""), None, Some("en_US.UTF-8")),
            GateOneLocale::En
        );
        assert_eq!(
            GateOneLocale::resolve(None, None, Some("  "), None, Some("en_US.UTF-8")),
            GateOneLocale::En
        );
        assert_eq!(
            GateOneLocale::resolve(None, None, Some(""), None, Some("ja_JP.UTF-8")),
            GateOneLocale::Ja
        );
        assert_eq!(
            GateOneLocale::resolve(
                None,
                None,
                Some(""),
                Some("ja_JP.UTF-8"),
                Some("en_US.UTF-8")
            ),
            GateOneLocale::Ja
        );
    }

    #[test]
    fn display_value_only_translates_structured_identity_values() {
        assert_eq!(
            GateOneLocale::En.display_value(UNMEASURED_VALUE),
            "unmeasured"
        );
        assert_eq!(
            GateOneLocale::En.display_value("generic.fallback=未計測"),
            "generic.fallback=unmeasured"
        );
        assert_eq!(
            GateOneLocale::En.display_value("note 未計測 tail"),
            "note 未計測 tail"
        );
        assert_eq!(
            GateOneLocale::En.display_value(DRAFT_BAND_ARM),
            "draft / unapproved"
        );
        assert_eq!(
            GateOneLocale::Ja.display_value(DRAFT_BAND_ARM),
            DRAFT_BAND_ARM
        );
    }
}
