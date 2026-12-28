use std::collections::BTreeSet;

use anyhow::{Context, bail};

use crate::planner::pack::catalog::PackLocator;

use super::acceptance::{NextAction, TerminalPresentation};
use super::confirmation::{ConfirmationIdentity, PackSelection};
use super::locale::{CheckKind, DRAFT_FULL_MEANING, FullMeaningKey, GateOneLocale, ProfileKind};
use super::pack_catalog;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GateOneSurface {
    Cli,
    CliCompact,
    Gui,
}

pub fn render_gate_one(
    identity: &ConfirmationIdentity,
    pack_locator: &PackLocator,
) -> anyhow::Result<String> {
    render_gate_one_for_events(identity, pack_locator, None)
}

pub fn render_gate_one_with_locale(
    identity: &ConfirmationIdentity,
    pack_locator: &PackLocator,
    locale: GateOneLocale,
) -> anyhow::Result<String> {
    render_gate_one_for_events_with_locale(identity, pack_locator, None, locale)
}

pub fn render_gate_one_for_events(
    identity: &ConfirmationIdentity,
    pack_locator: &PackLocator,
    events_path: Option<&std::path::Path>,
) -> anyhow::Result<String> {
    render_gate_one_for_events_with_locale(identity, pack_locator, events_path, GateOneLocale::Ja)
}

pub fn render_gate_one_for_events_with_locale(
    identity: &ConfirmationIdentity,
    pack_locator: &PackLocator,
    events_path: Option<&std::path::Path>,
    locale: GateOneLocale,
) -> anyhow::Result<String> {
    render_gate_one_for_events_with_locale_and_note(
        identity,
        pack_locator,
        events_path,
        locale,
        None,
    )
}

pub fn render_gate_one_for_events_with_locale_and_note(
    identity: &ConfirmationIdentity,
    pack_locator: &PackLocator,
    events_path: Option<&std::path::Path>,
    locale: GateOneLocale,
    note: Option<&str>,
) -> anyhow::Result<String> {
    render_gate_one_for_surface(
        identity,
        pack_locator,
        GateOneSurface::Cli,
        events_path,
        locale,
        note,
    )
}

pub fn render_gate_one_for_gui(
    identity: &ConfirmationIdentity,
    pack_locator: &PackLocator,
) -> anyhow::Result<String> {
    render_gate_one_for_surface(
        identity,
        pack_locator,
        GateOneSurface::Gui,
        None,
        GateOneLocale::Ja,
        None,
    )
}

pub(super) fn render_gate_one_compact_for_events(
    identity: &ConfirmationIdentity,
    pack_locator: &PackLocator,
    events_path: Option<&std::path::Path>,
) -> anyhow::Result<String> {
    render_gate_one_compact_for_events_with_locale(
        identity,
        pack_locator,
        events_path,
        GateOneLocale::Ja,
    )
}

pub(super) fn render_gate_one_compact_for_events_with_locale(
    identity: &ConfirmationIdentity,
    pack_locator: &PackLocator,
    events_path: Option<&std::path::Path>,
    locale: GateOneLocale,
) -> anyhow::Result<String> {
    render_gate_one_compact_for_events_with_locale_and_note(
        identity,
        pack_locator,
        events_path,
        locale,
        None,
    )
}

pub(super) fn render_gate_one_compact_for_events_with_locale_and_note(
    identity: &ConfirmationIdentity,
    pack_locator: &PackLocator,
    events_path: Option<&std::path::Path>,
    locale: GateOneLocale,
    note: Option<&str>,
) -> anyhow::Result<String> {
    render_gate_one_for_surface(
        identity,
        pack_locator,
        GateOneSurface::CliCompact,
        events_path,
        locale,
        note,
    )
}

fn render_gate_one_for_surface(
    identity: &ConfirmationIdentity,
    pack_locator: &PackLocator,
    surface: GateOneSurface,
    events_path: Option<&std::path::Path>,
    locale: GateOneLocale,
    note: Option<&str>,
) -> anyhow::Result<String> {
    validate_complete_identity_with_locator(identity, pack_locator)?;
    if surface == GateOneSurface::CliCompact {
        let mut raw =
            super::compact_presentation::compact_card_body(identity, pack_locator, locale)?;
        append_trailing_note(&mut raw, note);
        return Ok(crate::eval_events::final_sink_with_format(
            &raw,
            events_path,
            Some(std::path::Path::new(&identity.workspace)),
            locale.field_headings(),
            locale.boundary_headings(),
            None,
            None,
            |heading, value| (heading == locale.copy().request_heading).then(|| inline(value)),
        ));
    }
    let card_hash = identity.card_hash()?;
    let copy = locale.copy();
    let mut lines = vec![
        locale.copy().title.to_string(),
        String::new(),
        copy.section_run.to_string(),
        String::new(),
        format!("{}{}", copy.request_heading, identity.request),
        format!("{}{}", copy.work_heading, work_type(identity, locale)),
        format!(
            "{}{}",
            copy.route_basis_heading,
            identity
                .route_bases
                .iter()
                .map(|basis| locale.display_value(basis))
                .collect::<Vec<_>>()
                .join("; ")
        ),
        format!("{}{}", copy.contract_ref_heading, identity.contract_ref),
        String::new(),
        copy.section_required_checks.to_string(),
        String::new(),
    ];
    let mut guidance_lines = Vec::new();
    if let Some(guidance) = request_profile_mismatch_guidance(identity, locale) {
        guidance_lines.push(guidance);
    }
    if let Some(guidance) = model_profile_guidance(identity, locale) {
        guidance_lines.push(guidance);
    }
    for (offset, guidance) in guidance_lines.into_iter().enumerate() {
        lines.insert(6 + offset, guidance);
    }
    if let Some(manifest) = identity.draft_manifest.as_ref() {
        let mut profile_lines = vec![
            locale.profile_draft_line(&identity.profile, &manifest.assurance_ceiling),
            format!("{}{}", copy.manifest_heading, manifest.hash),
        ];
        if let Some(base) = manifest.base_profile.as_ref() {
            profile_lines.push(locale.overlay_line(
                &identity.profile,
                base,
                &manifest.source,
                &manifest.hash,
            ));
        }
        lines.splice(5..5, profile_lines);
    }
    if super::generic_route::is_generic_identity(identity) {
        lines.splice(
            5..5,
            [
                locale.profile_generic_line(&identity.profile),
                format!("- {}", locale.generic_gate_one_notice()),
            ],
        );
    }
    lines.extend(identity.contract_checks.iter().map(|check| {
        format!(
            "- {}",
            contract_check_description(&identity.profile, check, &identity.contract_ref, locale)
        )
    }));
    if identity
        .contract_checks
        .iter()
        .any(|check| check == "browser_route")
        && !identity
            .contract_checks
            .iter()
            .any(|check| check == "interaction_state")
    {
        lines.push(format!("- {}", locale.static_interaction_omitted_line()));
    }
    if surface != GateOneSurface::Gui {
        lines.extend(declaration_lines(identity, locale));
    }
    lines.extend([
        String::new(),
        copy.section_similar_runs.to_string(),
        String::new(),
        locale.passed_runs_line(
            identity.band_denominator,
            identity.band_full,
            &locale.display_value(&identity.band_rate),
        ),
        locale.comparison_line(
            &locale.display_value(&identity.band_arm),
            &locale.display_value(&identity.band_measurement),
        ),
        duration_estimate_line(identity, locale),
        format!(
            "{}{}",
            copy.evidence_heading,
            locale.display_value(&identity.band_source)
        ),
        format!(
            "{}{}",
            copy.passing_condition_heading,
            full_meaning(identity, locale)
        ),
        String::new(),
        copy.section_file_access.to_string(),
        String::new(),
        format!("{}{}", copy.scope_heading, identity.workspace),
    ]);
    if surface == GateOneSurface::Cli {
        lines.push(
            locale.granted_scope_line(&crate::tools::allow_policy::effective_confirmed_scope()),
        );
    }
    lines.extend([
        String::new(),
        copy.section_models_and_presets.to_string(),
        String::new(),
        format!(
            "{}{} / {}",
            copy.planner_model_heading, identity.pins.planner_provider, identity.pins.planner_model
        ),
        format!(
            "{}{} / {}",
            copy.executor_model_heading,
            identity.pins.executor_provider,
            identity.pins.executor_model
        ),
        match surface {
            GateOneSurface::Cli => {
                format!("{}{}", copy.planner_preset_heading, identity.pins.preset)
            }
            GateOneSurface::Gui => locale.preset_default_line(&identity.pins.preset),
            GateOneSurface::CliCompact => {
                unreachable!("compact Gate 1 cards render before the full card")
            }
        },
    ]);
    if let Some(base_url) = identity.pins.openai_compatible_base_url.as_deref() {
        lines.push(format!(
            "{}{}",
            copy.openai_compatible_base_url_heading,
            locale.display_value(base_url)
        ));
    }
    if let Some(context_budget) = identity.pins.openai_compatible_context_budget {
        lines.push(format!(
            "{}{}",
            copy.openai_compatible_context_budget_heading, context_budget
        ));
    }
    if let Some(think) = identity.pins.think {
        lines.push(format!(
            "{}{}",
            copy.ollama_thinking_heading,
            think.as_str()
        ));
    }
    lines.push(locale.recovery_limit_line(identity.recovery_plan_auto_runs));
    lines.push(locale.total_plan_limit_line(
        u16::from(identity.recovery_plan_auto_runs) + 1,
        identity.recovery_plan_auto_runs,
    ));
    lines.push(locale.time_cost_line(u16::from(identity.recovery_plan_auto_runs) + 1));
    render_pack(identity, pack_locator, &mut lines, locale)?;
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
    lines.push(locale.other_packs_line(&alternatives));
    lines.extend([
        String::new(),
        copy.section_confirmation.to_string(),
        String::new(),
        format!("{}{}", copy.confirmation_id_heading, card_hash),
        copy.proposal_notice.to_string(),
        match surface {
            GateOneSurface::Cli => locale.cli_confirm_line(&card_hash),
            GateOneSurface::Gui => copy.confirm_without_cli.to_string(),
            GateOneSurface::CliCompact => {
                unreachable!("compact Gate 1 cards render before the full card")
            }
        },
    ]);
    let mut raw = lines.join("\n");
    append_trailing_note(&mut raw, note);
    Ok(crate::eval_events::final_sink_with_format(
        &raw,
        events_path,
        Some(std::path::Path::new(&identity.workspace)),
        locale.field_headings(),
        locale.boundary_headings(),
        None,
        None,
        |heading, value| (heading == copy.request_heading).then(|| inline(value)),
    ))
}

fn append_trailing_note(raw: &mut String, note: Option<&str>) {
    if let Some(note) = note {
        raw.push_str("\n\n");
        raw.push_str(note);
    }
}

fn duration_estimate_line(identity: &ConfirmationIdentity, locale: GateOneLocale) -> String {
    let estimate = super::band_catalog::duration_for_labels(
        &identity.profile,
        &identity.intent,
        &identity.task_family,
    )
    .map(|estimate| (estimate.average_minutes(), estimate.sample_count));
    locale.duration_line(estimate)
}

fn inline(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn work_type(identity: &ConfirmationIdentity, locale: GateOneLocale) -> String {
    let profile = match identity.profile.as_str() {
        "python-cli" => locale.profile_text(ProfileKind::PythonCli),
        "nextjs" => locale.profile_text(ProfileKind::Nextjs),
        "data" => locale.profile_text(ProfileKind::Data),
        "ingest" => locale.profile_text(ProfileKind::Ingest),
        _ => identity.profile.as_str(),
    };
    let intent = locale
        .intent_text(identity.intent.as_str())
        .unwrap_or(identity.intent.as_str());
    let family = locale
        .family_text(identity.task_family.as_str())
        .unwrap_or(identity.task_family.as_str());
    format!(
        "{intent} ({}): {profile} ({}) / {family} ({})",
        identity.intent, identity.profile, identity.task_family
    )
}

pub(super) fn request_profile_mismatch_guidance(
    identity: &ConfirmationIdentity,
    locale: GateOneLocale,
) -> Option<String> {
    let mut request_profiles = BTreeSet::new();
    for basis in &identity.route_bases {
        let Some((rule, observation)) = basis.split_once('=') else {
            continue;
        };
        if rule.starts_with("request.profile.") {
            request_profiles.insert(super::route::canonical_profile_name(observation));
        }
    }
    if request_profiles.is_empty() {
        return None;
    }
    let chosen = super::route::canonical_profile_name(&identity.profile);
    if request_profiles.contains(&chosen) {
        return None;
    }
    let request_profiles = request_profiles.into_iter().collect::<Vec<_>>().join(", ");
    let request_words = super::route::request_profile_words(&identity.request);
    let request_words = (!request_words.is_empty()).then(|| request_words.join(", "));
    Some(match (locale, request_words) {
        (GateOneLocale::En, Some(words)) => format!(
            "- Note: The request words ({words}) point to {request_profiles}; the chosen profile is {chosen}."
        ),
        (GateOneLocale::En, None) => format!(
            "- Note: The request words point to {request_profiles}; the chosen profile is {chosen}."
        ),
        (GateOneLocale::Ja, Some(words)) => format!(
            "- 注: 依頼の語（{words}）は {request_profiles} を示していますが、選ばれたプロファイルは {chosen} です。"
        ),
        (GateOneLocale::Ja, None) => format!(
            "- 注: 依頼の語は {request_profiles} を示していますが、選ばれたプロファイルは {chosen} です。"
        ),
    })
}

pub(super) fn model_profile_guidance(
    identity: &ConfirmationIdentity,
    locale: GateOneLocale,
) -> Option<String> {
    if !identity
        .route_bases
        .iter()
        .any(|basis| basis.starts_with("model.profile="))
    {
        return None;
    }
    Some(match locale {
        GateOneLocale::En => {
            "- Note: The model chose this profile. If it is wrong, change it with /profile <name> or --profile <name>, or rephrase the request.".to_string()
        }
        GateOneLocale::Ja => {
            "- 注: この profile は model が選びました。違う場合は、/profile <名> か --profile <名> で変えるか、依頼を言い直してください。".to_string()
        }
    })
}

pub(super) fn contract_check_description(
    profile: &str,
    check: &str,
    contract_ref: &str,
    locale: GateOneLocale,
) -> String {
    let kind = match (profile, check) {
        ("python-cli", "C1") => CheckKind::PythonCliC1,
        ("python-cli", "C2") => CheckKind::PythonCliC2,
        ("python-cli", "C3") => CheckKind::PythonCliC3,
        ("python-cli", "C4") => CheckKind::PythonCliC4,
        ("data", "E1") => CheckKind::DataE1,
        ("data", "E2") => CheckKind::DataE2,
        ("data", "E3") => CheckKind::DataE3,
        ("data", "E4") => CheckKind::DataE4,
        ("ingest", "N1") => CheckKind::IngestN1,
        ("ingest", "N2") => CheckKind::IngestN2,
        ("ingest", "N3") => CheckKind::IngestN3,
        ("ingest", "N4") => CheckKind::IngestN4,
        ("ingest", "N5") => CheckKind::IngestN5,
        ("nextjs", "build") => CheckKind::NextjsBuild,
        ("nextjs", "browser_route") => CheckKind::NextjsBrowserRoute,
        ("nextjs", "interaction_state") => CheckKind::NextjsInteractionState,
        ("nextjs", "T1_testimony") => CheckKind::NextjsT1Testimony,
        ("generic", "generic_execution_honesty") => CheckKind::GenericExecutionHonesty,
        _ => return locale.unknown_check_description(check, contract_ref),
    };
    format!("{check} — {}", locale.check_description(kind))
}

pub(super) fn declaration_lines(
    identity: &ConfirmationIdentity,
    locale: GateOneLocale,
) -> Vec<String> {
    let mut lines = identity
        .declared_verify
        .iter()
        .map(|command| locale.declared_verify_line(command))
        .collect::<Vec<_>>();
    if !identity.profile_inference_suppressed.is_empty() {
        lines.push(locale.suppressed_profile_line(&identity.profile_inference_suppressed));
    }
    lines
}

fn full_meaning(identity: &ConfirmationIdentity, locale: GateOneLocale) -> &str {
    if !identity.declared_verify.is_empty() {
        return locale.declared_full_meaning();
    }
    match (identity.profile.as_str(), identity.intent.as_str()) {
        ("python-cli", "create") => locale.full_meaning_text(FullMeaningKey::PythonCliCreate),
        ("data", "create") => locale.full_meaning_text(FullMeaningKey::DataCreate),
        ("ingest", "create") => locale.full_meaning_text(FullMeaningKey::IngestCreate),
        ("nextjs", "create") => {
            if identity
                .contract_checks
                .iter()
                .any(|check| check == "interaction_state")
            {
                locale.full_meaning_text(FullMeaningKey::NextjsCreate)
            } else {
                locale.full_meaning_text(FullMeaningKey::NextjsStaticPage)
            }
        }
        ("generic", _) => locale.generic_full_meaning(),
        (_, "fix") => locale.full_meaning_text(FullMeaningKey::Fix),
        (_, "investigate") => locale.full_meaning_text(FullMeaningKey::Investigate),
        _ if identity.draft_manifest.is_some() && identity.full_meaning == DRAFT_FULL_MEANING => {
            locale.draft_full_meaning()
        }
        _ => identity.full_meaning.as_str(),
    }
}

pub fn render_gate_three(
    identity: &ConfirmationIdentity,
    terminal: &TerminalPresentation,
) -> anyhow::Result<String> {
    render_gate_three_with(identity, terminal, validate_terminal_identity, &[])
}

/// [`render_gate_three`] whose identity is validated through a locator, for a
/// REPL or GUI that reads a local or repository pack. The admitted-only
/// [`render_gate_three`] stays for callers with no operator root.
pub fn render_gate_three_with_locator(
    identity: &ConfirmationIdentity,
    terminal: &TerminalPresentation,
    locator: &PackLocator,
) -> anyhow::Result<String> {
    render_gate_three_with_locator_and_unverified(identity, terminal, locator, &[])
}

/// [`render_gate_three_with_locator`] with the run-key-matched unverified
/// README line list supplied by a config-aware caller.
pub fn render_gate_three_with_locator_and_unverified(
    identity: &ConfirmationIdentity,
    terminal: &TerminalPresentation,
    locator: &PackLocator,
    unverified: &[String],
) -> anyhow::Result<String> {
    render_gate_three_with(
        identity,
        terminal,
        |identity, terminal| validate_terminal_identity_with_locator(identity, terminal, locator),
        unverified,
    )
}

fn render_gate_three_with(
    identity: &ConfirmationIdentity,
    terminal: &TerminalPresentation,
    validate: impl Fn(&ConfirmationIdentity, &TerminalPresentation) -> anyhow::Result<()>,
    unverified_lines: &[String],
) -> anyhow::Result<String> {
    validate(identity, terminal)?;
    if super::generic_route::is_generic_profile(&identity.profile)
        && identity.declared_verify.is_empty()
    {
        bail!("generic runs have no Gate 3 acceptance");
    }
    if !terminal.full {
        bail!("non-full terminals must use Gate 4");
    }
    let confirmed_meaning = if identity.declared_verify.is_empty() {
        identity.full_meaning.as_str()
    } else {
        full_meaning(identity, GateOneLocale::Ja)
    };
    let continued_modification = if super::generic_route::is_generic_profile(&identity.profile) {
        "- human_directive: not applicable — generic profile does not support directive continuation"
    } else {
        "- human_directive: available — enter `/directive <instruction>`; the full check set is frozen before confirmed dispatch"
    };
    let unverified = unverified_readme_lines_note(unverified_lines, GateOneLocale::En);
    let unverified = unverified
        .map(|line| format!("\n\n{line}"))
        .unwrap_or_default();
    Ok(format!(
        "# Gate 3 — Acceptance\n\nConfirmed Full meaning: {}\n\n{}\n\n## Continued modification\n\n{continued_modification}{unverified}",
        confirmed_meaning, terminal.acceptance_sheet
    ))
}

pub fn render_gate_four(
    identity: &ConfirmationIdentity,
    terminal: &TerminalPresentation,
    actions: &[(NextAction, bool, &str)],
) -> anyhow::Result<String> {
    render_gate_four_with_locale(identity, terminal, actions, GateOneLocale::Ja)
}

pub fn render_gate_four_with_locale(
    identity: &ConfirmationIdentity,
    terminal: &TerminalPresentation,
    actions: &[(NextAction, bool, &str)],
    locale: GateOneLocale,
) -> anyhow::Result<String> {
    render_gate_four_with(
        identity,
        terminal,
        actions,
        validate_terminal_identity,
        locale,
        &[],
    )
}

/// [`render_gate_four`] whose identity is validated through a locator, for a
/// REPL or GUI that reads a local or repository pack.
pub fn render_gate_four_with_locator(
    identity: &ConfirmationIdentity,
    terminal: &TerminalPresentation,
    actions: &[(NextAction, bool, &str)],
    locator: &PackLocator,
) -> anyhow::Result<String> {
    render_gate_four_with_locator_and_locale(
        identity,
        terminal,
        actions,
        locator,
        GateOneLocale::Ja,
    )
}

pub fn render_gate_four_with_locator_and_locale(
    identity: &ConfirmationIdentity,
    terminal: &TerminalPresentation,
    actions: &[(NextAction, bool, &str)],
    locator: &PackLocator,
    locale: GateOneLocale,
) -> anyhow::Result<String> {
    render_gate_four_with_locator_and_locale_and_unverified(
        identity,
        terminal,
        actions,
        locator,
        locale,
        &[],
    )
}

/// [`render_gate_four_with_locator_and_locale`] with the run-key-matched
/// unverified README line list supplied by a config-aware caller.
pub fn render_gate_four_with_locator_and_locale_and_unverified(
    identity: &ConfirmationIdentity,
    terminal: &TerminalPresentation,
    actions: &[(NextAction, bool, &str)],
    locator: &PackLocator,
    locale: GateOneLocale,
    unverified: &[String],
) -> anyhow::Result<String> {
    render_gate_four_with(
        identity,
        terminal,
        actions,
        |identity, terminal| validate_terminal_identity_with_locator(identity, terminal, locator),
        locale,
        unverified,
    )
}

fn render_gate_four_with(
    identity: &ConfirmationIdentity,
    terminal: &TerminalPresentation,
    actions: &[(NextAction, bool, &str)],
    validate: impl Fn(&ConfirmationIdentity, &TerminalPresentation) -> anyhow::Result<()>,
    locale: GateOneLocale,
    unverified_lines: &[String],
) -> anyhow::Result<String> {
    validate(identity, terminal)?;
    if !terminal.full && terminal.unmeasured_complete {
        return Ok(format!(
            "# Unmeasured completion — generic\n\n{}\n\nConfirmed Full meaning: {}\n\n{}",
            locale.generic_unmeasured_terminal_notice(),
            full_meaning(identity, locale),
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
    let confirmed_meaning = if identity.declared_verify.is_empty() {
        identity.full_meaning.as_str()
    } else {
        full_meaning(identity, locale)
    };
    let unverified = unverified_readme_lines_note(unverified_lines, locale);
    let unverified = unverified
        .map(|line| format!("\n\n{line}"))
        .unwrap_or_default();
    Ok(format!(
        "# Gate 4 — Failure and next action\n\n{}\n\nConfirmed Full meaning: {}\n\n{}\n\n## Section 5\n\n{}\n\n## Typed next actions\n\n{}\n{unverified}",
        summary, confirmed_meaning, terminal.acceptance_sheet, section5, action_lines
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

fn unverified_readme_lines_note(lines: &[String], locale: GateOneLocale) -> Option<String> {
    crate::completion_metadata::cli::unverified_readme_lines_note(
        lines,
        locale == GateOneLocale::Ja,
    )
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
    if actions
        .iter()
        .any(|(action, enabled, _)| *action == NextAction::ApprovalRequired && *enabled)
    {
        return NextAction::ApprovalRequired;
    }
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

fn approval_required_guidance() -> &'static str {
    if crate::tools::allow_policy::effective_confirmed_scope().covers_confirmed_scope() {
        "承認が不足している: 確認したカードの許可範囲内で依頼し直すか、信頼できる workspace で `--yes` を使って再起動してください（拒否メッセージの `--allow ...` は確認で付与された範囲を表します）"
    } else {
        "承認が不足している: 確認したカードの許可範囲内で依頼し直すか、`/exit` 後に `--allow` を広げるか、信頼できる workspace で `--yes` を使って再起動してください（拒否メッセージの `--allow ...` は確認で付与された範囲を表します）"
    }
}

fn approval_required_operation() -> &'static str {
    if crate::tools::allow_policy::effective_confirmed_scope().covers_confirmed_scope() {
        "確認したカードの許可範囲内で再入力するか、`/exit` 後に信頼できる workspace で `--yes` を付けて再起動する"
    } else {
        "確認したカードの許可範囲内で再入力するか、`/exit` 後に `--allow` を広げて再起動する（または信頼できる workspace で `--yes`）"
    }
}

fn next_action_guidance(action: NextAction) -> &'static str {
    match action {
        NextAction::Retry => "同じ依頼を再入力し、新しい Gate 1 を確認",
        NextAction::RecoveryCircle => {
            "`/resume <run-id|yaml-path>` で失敗証拠を引き継ぎ、Gate 1 を確認"
        }
        NextAction::ElevatedModel => "`/exit` 後に上位モデルを指定して再起動し、同じ依頼を再入力",
        NextAction::ApprovalRequired => approval_required_guidance(),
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
        NextAction::ApprovalRequired => approval_required_operation(),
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
    locale: GateOneLocale,
) -> anyhow::Result<()> {
    let copy = locale.copy();
    match &identity.pack {
        PackSelection::None => {
            lines.push(format!(
                "{}{}",
                copy.additional_pack_heading, copy.none_selected
            ));
            lines.push(format!("{}{}", copy.pack_exact_id_heading, copy.none));
        }
        PackSelection::Pinned {
            id,
            version,
            hash,
            point,
            source,
        } => {
            lines.push(format!("{}{id}@{version}", copy.additional_pack_heading));
            lines.push(format!("{}{hash}", copy.pack_exact_id_heading));
            lines.push(format!(
                "{}{}",
                copy.pack_source_heading,
                locale.pack_source_label(*source)
            ));
            lines.push(format!("{}{point}", copy.pack_point_heading));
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

fn validate_complete_identity_with_locator(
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
    use crate::tui::boundary_shell::confirmation::{DraftManifestIdentity, ExecutionPins};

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
                openai_compatible_base_url: None,
                openai_compatible_context_budget: None,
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
    fn unverified_readme_lines_note_is_appended_to_gate_three_and_gate_four() {
        use clap::Parser;

        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        std::fs::write(&events, "{\"event\":\"run_start\"}\n").unwrap();
        let mut config = crate::config::Config::from_cli(crate::cli::Cli::parse_from([
            "commandagent",
            "--cwd",
            dir.path().to_str().unwrap(),
            "--profile",
            "python-cli",
        ]))
        .unwrap();
        config.eval_events_path = Some(events);
        let run_key = crate::planner::profiles::python_cli::runtime::run_key_for_config(&config)
            .expect("run key for test events file");
        let evidence = dir.path().join(".commandagent/evidence");
        std::fs::create_dir_all(&evidence).unwrap();
        std::fs::write(
            evidence.join("cli-assurance.json"),
            serde_json::to_vec(&serde_json::json!({
                "status": "full",
                "assurance": "full",
                "evidence": {
                    "probe_attempted": true,
                    "binding_intact": true,
                    "checks": {}
                },
                "reasons": [],
                "unverified_readme_lines": [
                    "README.md:10",
                    "README.md:12",
                    "README.md:14",
                    "README.md:20"
                ],
                "run_key": run_key
            }))
            .unwrap(),
        )
        .unwrap();
        let lines = crate::completion_metadata::cli::unverified_readme_lines_for_config(
            &config,
            "python-cli",
        );
        assert_eq!(
            lines,
            vec![
                "README.md:10".to_string(),
                "README.md:12".to_string(),
                "README.md:14".to_string(),
                "README.md:20".to_string()
            ]
        );
        let mut identity = identity(PackSelection::None);
        identity.workspace = dir.path().to_string_lossy().to_string();
        let locator = PackLocator::new(Path::new(env!("CARGO_MANIFEST_DIR")));
        let sheet = "# Acceptance sheet\n\nverdict: full".to_string();
        let terminal =
            TerminalPresentation::new(identity.card_hash().unwrap(), sheet.clone(), true, None)
                .unwrap();
        let without_config = render_gate_three(&identity, &terminal).unwrap();
        assert!(
            !without_config.contains("README lines not verified:"),
            "{without_config}"
        );
        let rendered =
            render_gate_three_with_locator_and_unverified(&identity, &terminal, &locator, &lines)
                .unwrap();
        assert!(
            rendered.contains(
                "README lines not verified: 4 (first 3: README.md:10, README.md:12, README.md:14)"
            ),
            "{rendered}"
        );

        let failed_sheet = "# Acceptance sheet\n\nverdict: partial".to_string();
        let terminal = TerminalPresentation::new(
            identity.card_hash().unwrap(),
            failed_sheet,
            false,
            Some("partial".to_string()),
        )
        .unwrap();
        let actions = [(NextAction::Close, true, "records no further action")];
        let without_config = render_gate_four(&identity, &terminal, &actions).unwrap();
        assert!(!without_config.contains("README.md:10"), "{without_config}");
        let ja = render_gate_four_with_locator_and_locale_and_unverified(
            &identity,
            &terminal,
            &actions,
            &locator,
            GateOneLocale::Ja,
            &lines,
        )
        .unwrap();
        assert!(
            ja.contains(
                "README のうち、確かめていない行：4 行（先頭 3 件：README.md:10, README.md:12, README.md:14）"
            ),
            "{ja}"
        );
        let en = render_gate_four_with_locator_and_locale_and_unverified(
            &identity,
            &terminal,
            &actions,
            &locator,
            GateOneLocale::En,
            &lines,
        )
        .unwrap();
        assert!(
            en.contains(
                "README lines not verified: 4 (first 3: README.md:10, README.md:12, README.md:14)"
            ),
            "{en}"
        );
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

    #[test]
    fn english_locale_renders_the_full_card_with_english_labels() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let identity = identity(PackSelection::None);
        let locator = PackLocator::new(root);
        let card_hash = identity.card_hash().unwrap();

        let card = render_gate_one_with_locale(&identity, &locator, GateOneLocale::En).unwrap();
        for required in [
            "# Gate 1 — Confirmation before execution",
            "## What will run",
            "- Request: create a CLI",
            "- Work: Create a new feature (create): Python CLI tool (python-cli) / generic (generic)",
            "## Required checks",
            "C1 — Behavior: normal commands succeed",
            "C4 — Reproducibility: rerunning the same case",
            "## Similar run results",
            "0 of 3 (0%)",
            "## File access",
            "- Writable scope: ",
            "## Models and presets",
            "- Planner model: ollama / planner",
            "- Executor model: ollama / executor",
            "- Planner preset: profile",
            "- Additional verification pack: none",
            "- Exact verification pack ID: none",
            "## Confirmation",
            "- Confirmation ID (changes if any content changes): sha256:",
            "This is a proposal, not an execution result.",
            "In the CLI, use /confirm sha256:",
        ] {
            assert!(card.contains(required), "missing {required:?}: {card}");
        }
        assert!(!card.contains("- 依頼:"), "{card}");
        assert!(card.contains(&card_hash), "{card}");
    }

    #[test]
    fn ja_env_resolution_renders_the_japanese_card_and_c_unset_render_english() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let identity = identity(PackSelection::None);
        let locator = PackLocator::new(root);
        let japanese = render_gate_one(&identity, &locator).unwrap();
        let english = render_gate_one_with_locale(&identity, &locator, GateOneLocale::En).unwrap();
        for locale in [
            GateOneLocale::Ja,
            GateOneLocale::resolve(None, None, Some("ja_JP.UTF-8"), None, Some("en_US.UTF-8")),
            GateOneLocale::resolve(None, None, None, None, Some("ja_JP.UTF-8")),
            GateOneLocale::resolve(None, None, None, Some("ja_JP.UTF-8"), Some("en_US.UTF-8")),
            GateOneLocale::resolve(
                Some(GateOneLocale::Ja),
                None,
                Some("C"),
                None,
                Some("en_US.UTF-8"),
            ),
        ] {
            let rendered = render_gate_one_with_locale(&identity, &locator, locale).unwrap();
            assert_eq!(rendered, japanese);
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
            GateOneLocale::resolve(None, None, None, None, Some("en_US.UTF-8")),
        ] {
            let rendered = render_gate_one_with_locale(&identity, &locator, locale).unwrap();
            assert_eq!(rendered, english);
        }
    }

    #[test]
    fn card_hash_is_identical_between_english_and_japanese_cards() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let identity = identity(PackSelection::None);
        let locator = PackLocator::new(root);
        let before = identity.clone();
        let ja = render_gate_one_with_locale(&identity, &locator, GateOneLocale::Ja).unwrap();
        let en = render_gate_one_with_locale(&identity, &locator, GateOneLocale::En).unwrap();

        assert_eq!(identity.card_hash().unwrap(), before.card_hash().unwrap());
        let hash = identity.card_hash().unwrap();
        assert!(ja.contains(&hash), "{ja}");
        assert!(en.contains(&hash), "{en}");
    }

    #[test]
    fn english_request_heading_redacts_spaced_and_multiline_secrets() {
        use crate::sensitive_data::{SecretCatalog, install_scope, reset_scopes_for_tests};

        reset_scopes_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let workspace = std::fs::canonicalize(dir.path()).unwrap();
        let events = workspace.join("events.jsonl");
        let spaced = "SYNTHETIC_GATE_SPACE_A  SYNTHETIC_GATE_SPACE_B";
        let multiline = "SYNTHETIC_GATE_NL_A\nSYNTHETIC_GATE_NL_B";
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
            let card = render_gate_one_for_events_with_locale(
                &identity,
                &locator,
                Some(&events),
                GateOneLocale::En,
            )
            .unwrap();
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

    #[test]
    fn gui_card_stays_japanese() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let identity = identity(PackSelection::None);
        let locator = PackLocator::new(root);

        let gui = render_gate_one_for_gui(&identity, &locator).unwrap();

        assert!(gui.contains("# Gate 1 — 実行前の確認"), "{gui}");
        assert!(gui.contains("- 依頼: create a CLI"), "{gui}");
        assert!(!gui.contains("- Request:"), "{gui}");
    }

    #[test]
    fn english_draft_card_has_no_japanese_and_keeps_the_same_hash() {
        use crate::tui::boundary_shell::locale::{DRAFT_BAND_ARM, DRAFT_FULL_MEANING};

        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let locator = PackLocator::new(root);
        let mut draft = identity(PackSelection::None);
        draft.profile = "static-site".to_string();
        draft.draft_manifest = Some(DraftManifestIdentity {
            source: "operator-local".to_string(),
            path: "profiles/static-site.yaml".to_string(),
            hash: "sha256:draft".to_string(),
            assurance_ceiling: "static".to_string(),
            base_profile: None,
        });
        draft.band_full = 0;
        draft.band_denominator = 0;
        draft.band_rate = "未計測".to_string();
        draft.band_arm = DRAFT_BAND_ARM.to_string();
        draft.band_measurement = "未計測".to_string();
        draft.band_source = "未計測".to_string();
        draft.full_meaning = DRAFT_FULL_MEANING.to_string();
        let hash = draft.card_hash().unwrap();

        let en = render_gate_one_with_locale(&draft, &locator, GateOneLocale::En).unwrap();
        for required in [
            "- Profile: static-site (draft / unapproved / assurance ceiling static)",
            "- Comparison: draft / unapproved; evidence up to unmeasured",
            "- Passing condition: Even when all required manifest checks pass, an unapproved profile's assurance ceiling remains static",
        ] {
            assert!(en.contains(required), "missing {required:?}: {en}");
        }
        for japanese in ["未計測", "未承認", "manifest の", "保証上限"] {
            assert!(!en.contains(japanese), "{japanese} leaked into {en}");
        }
        assert_eq!(draft.card_hash().unwrap(), hash);

        let ja = render_gate_one_with_locale(&draft, &locator, GateOneLocale::Ja).unwrap();
        assert!(
            ja.contains("- 比較対象: draft / 未承認; 未計測 までの証跡"),
            "{ja}"
        );
        assert!(
            ja.contains(&format!("- 合格の条件: {DRAFT_FULL_MEANING}")),
            "{ja}"
        );
        assert_eq!(draft.card_hash().unwrap(), hash);
    }

    #[test]
    fn english_card_localizes_pinned_stale_and_overlay_packs() {
        const ASSIST: &str = r#"schema_version: commandagent.pack.assist/v0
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
  - point: cli-validation
    source: c3_binding
    required: true
    params:
      max_claims: 64
      max_bytes_per_text: 4000
      max_rendered_bytes: 64000
"#;

        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join("packs/cli-assist/1.1.0");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("assist.yaml"), ASSIST).unwrap();
        let hash = crate::planner::pack::exact_byte_hash(Some(ASSIST.as_bytes()), None);
        std::fs::write(directory.join("pack.sha256"), format!("{hash}\n")).unwrap();
        let locator = PackLocator::new(temp.path());

        let pinned = identity(PackSelection::Pinned {
            id: "cli-assist".to_string(),
            version: "1.1.0".to_string(),
            hash: ADMITTED_PACKS[1].hash.to_string(),
            point: "cli-validation".to_string(),
            source: PackSource::Admitted,
        });
        let pinned_card =
            render_gate_one_with_locale(&pinned, &locator, GateOneLocale::En).unwrap();
        for required in [
            "- Additional verification pack: cli-assist@1.1.0",
            &format!("- Exact verification pack ID: {}", ADMITTED_PACKS[1].hash),
            "- Verification pack source: admitted",
            "- Verification point: cli-validation",
            "- Verification pack status: byte-identical",
        ] {
            assert!(
                pinned_card.contains(required),
                "missing {required:?}: {pinned_card}"
            );
        }
        assert!(!pinned_card.contains("検証パック"), "{pinned_card}");

        let stale_bytes = format!("{ASSIST}\n# stale bytes\n");
        std::fs::write(directory.join("assist.yaml"), &stale_bytes).unwrap();
        let stale_hash = crate::planner::pack::exact_byte_hash(Some(stale_bytes.as_bytes()), None);
        std::fs::write(directory.join("pack.sha256"), format!("{stale_hash}\n")).unwrap();
        let stale = identity(PackSelection::Pinned {
            id: "cli-assist".to_string(),
            version: "1.1.0".to_string(),
            hash: ADMITTED_PACKS[1].hash.to_string(),
            point: "cli-validation".to_string(),
            source: PackSource::Admitted,
        });
        let stale_card = render_gate_one_with_locale(&stale, &locator, GateOneLocale::En).unwrap();
        assert!(
            stale_card.contains(&format!(
                "- Warning: verification pack changed (confirmed {}, current ",
                ADMITTED_PACKS[1].hash
            )),
            "{stale_card}"
        );
        assert!(!stale_card.contains("- 警告:"), "{stale_card}");
        assert!(!stale_card.contains("検証パックが変更"), "{stale_card}");

        let mut overlay = identity(PackSelection::None);
        overlay.draft_manifest = Some(DraftManifestIdentity {
            source: "draft-source".to_string(),
            path: "draft/manifest.toml".to_string(),
            hash: "sha256:draftmanifest".to_string(),
            assurance_ceiling: "static".to_string(),
            base_profile: Some("ingest".to_string()),
        });
        let overlay_card =
            render_gate_one_with_locale(&overlay, &locator, GateOneLocale::En).unwrap();
        assert!(
            overlay_card.contains(
                "- overlay: python-cli / base: ingest (admitted) / source: draft-source / sha256:draftmanifest"
            ),
            "{overlay_card}"
        );
        assert!(!overlay_card.contains("（admitted）"), "{overlay_card}");
    }

    #[test]
    fn draft_fix_card_keeps_the_preexisting_japanese_condition_and_english_fix() {
        use crate::tui::boundary_shell::locale::DRAFT_FULL_MEANING;

        let temp = tempfile::tempdir().unwrap();
        let locator = PackLocator::new(temp.path());
        let mut draft = identity(PackSelection::None);
        draft.intent = "fix".to_string();
        draft.draft_manifest = Some(DraftManifestIdentity {
            source: "operator-local".to_string(),
            path: "profiles/static-site.yaml".to_string(),
            hash: "sha256:draft".to_string(),
            assurance_ceiling: "static".to_string(),
            base_profile: None,
        });
        draft.full_meaning = DRAFT_FULL_MEANING.to_string();

        let ja = render_gate_one_with_locale(&draft, &locator, GateOneLocale::Ja).unwrap();
        assert!(
            ja.contains(
                "- 合格の条件: 修正前の問題が再現し、修正後のチェックが合格し、回帰が残っていないこと"
            ),
            "{ja}"
        );
        assert!(
            !ja.contains(&format!("- 合格の条件: {DRAFT_FULL_MEANING}")),
            "{ja}"
        );

        let en = render_gate_one_with_locale(&draft, &locator, GateOneLocale::En).unwrap();
        assert!(
            en.contains(
                "- Passing condition: The original problem reproduces before the fix, checks pass after the fix, and no regressions remain"
            ),
            "{en}"
        );
        assert!(!en.contains("修正前"), "{en}");
    }

    #[test]
    fn model_chosen_profile_guidance_appears_in_full_and_compact_cards() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let locator = PackLocator::new(root);
        let mut identity = identity(PackSelection::None);
        identity
            .route_bases
            .push("model.profile=python-cli".to_string());
        for (locale, expected) in [
            (
                GateOneLocale::En,
                "- Note: The model chose this profile. If it is wrong, change it with /profile <name> or --profile <name>, or rephrase the request.",
            ),
            (
                GateOneLocale::Ja,
                "- 注: この profile は model が選びました。違う場合は、/profile <名> か --profile <名> で変えるか、依頼を言い直してください。",
            ),
        ] {
            let full = render_gate_one_with_locale(&identity, &locator, locale).unwrap();
            assert!(full.contains(expected), "{locale:?}: {full}");
            assert!(!full.contains("/profile python-cli"), "{locale:?}: {full}");
            assert!(!full.contains("--profile python-cli"), "{locale:?}: {full}");
            let compact =
                crate::tui::boundary_shell::compact_presentation::render_gate_one_compact_with_locale(
                    &identity, &locator, None, locale,
                )
                .unwrap();
            assert!(compact.contains(expected), "{locale:?}: {compact}");
            assert!(
                !compact.contains("/profile python-cli"),
                "{locale:?}: {compact}"
            );
            assert!(
                !compact.contains("--profile python-cli"),
                "{locale:?}: {compact}"
            );
            assert!(
                compact.lines().count() <= 15,
                "{locale:?}: {} lines: {compact}",
                compact.lines().count()
            );
        }
    }

    #[test]
    fn request_profile_mismatch_line_appears_in_full_compact_and_gui_cards() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let locator = PackLocator::new(root);
        let mut identity = identity(PackSelection::None);
        identity.profile = "nextjs".to_string();
        identity.route_bases = vec![
            "request.profile.cli=python-cli".to_string(),
            "explicit.profile=nextjs".to_string(),
        ];
        let en_line =
            "- Note: The request words (cli) point to python-cli; the chosen profile is nextjs.";
        let ja_line = "- 注: 依頼の語（cli）は python-cli を示していますが、選ばれたプロファイルは nextjs です。";
        let en = render_gate_one_with_locale(&identity, &locator, GateOneLocale::En).unwrap();
        assert!(en.contains(en_line), "{en}");
        let ja = render_gate_one_with_locale(&identity, &locator, GateOneLocale::Ja).unwrap();
        assert!(ja.contains(ja_line), "{ja}");
        let gui = render_gate_one_for_gui(&identity, &locator).unwrap();
        assert!(gui.contains(ja_line), "{gui}");
        for locale in [GateOneLocale::En, GateOneLocale::Ja] {
            let compact =
                crate::tui::boundary_shell::compact_presentation::render_gate_one_compact_with_locale(
                    &identity, &locator, None, locale,
                )
                .unwrap();
            let expected = if locale == GateOneLocale::En {
                en_line
            } else {
                ja_line
            };
            assert!(compact.contains(expected), "{locale:?}: {compact}");
            assert!(
                compact.lines().count() <= 15,
                "{locale:?}: {} lines:\n{compact}",
                compact.lines().count()
            );
        }
    }

    #[test]
    fn csv_request_mismatch_line_uses_the_read_word_not_the_rule_name() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let locator = PackLocator::new(root);
        let mut identity = identity(PackSelection::None);
        identity.request = "Create a csv export button".to_string();
        identity.profile = "nextjs".to_string();
        identity.route_bases = vec![
            "request.profile.data=data".to_string(),
            "explicit.profile=nextjs".to_string(),
        ];
        let en = render_gate_one_with_locale(&identity, &locator, GateOneLocale::En).unwrap();
        assert!(
            en.contains(
                "- Note: The request words (csv) point to data; the chosen profile is nextjs."
            ),
            "{en}"
        );
        assert!(!en.contains("(data)"), "{en}");
        let ja = render_gate_one_with_locale(&identity, &locator, GateOneLocale::Ja).unwrap();
        assert!(
            ja.contains(
                "- 注: 依頼の語（csv）は data を示していますが、選ばれたプロファイルは nextjs です。"
            ),
            "{ja}"
        );
    }

    /// Issue #1455 fix3: the note-taking entry with `None` is byte-identical to
    /// the existing entry.
    #[test]
    fn gate_one_note_entry_without_note_matches_the_card_byte_for_byte() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let identity = identity(PackSelection::None);
        let locator = PackLocator::new(root);
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");

        for locale in [GateOneLocale::Ja, GateOneLocale::En] {
            let card =
                render_gate_one_for_events_with_locale(&identity, &locator, Some(&events), locale)
                    .unwrap();
            let with_none = render_gate_one_for_events_with_locale_and_note(
                &identity,
                &locator,
                Some(&events),
                locale,
                None,
            )
            .unwrap();
            assert_eq!(with_none, card, "{locale:?}");
        }
    }

    /// Issue #1455 fix3: an ordinary note is appended after the unchanged card,
    /// showing the card and note went through one final sink.
    #[test]
    fn gate_one_note_is_appended_once_after_the_unchanged_card() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let identity = identity(PackSelection::None);
        let locator = PackLocator::new(root);
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        const NOTE: &str = "Note: ordinary detail annotation";

        for locale in [GateOneLocale::Ja, GateOneLocale::En] {
            let card =
                render_gate_one_for_events_with_locale(&identity, &locator, Some(&events), locale)
                    .unwrap();
            let with_note = render_gate_one_for_events_with_locale_and_note(
                &identity,
                &locator,
                Some(&events),
                locale,
                Some(NOTE),
            )
            .unwrap();
            assert_eq!(with_note, format!("{card}\n\n{NOTE}"), "{locale:?}");
        }
    }

    /// Issue #1455 fix3: a registered secret in the note is scrubbed once, not
    /// double-redacted.
    #[test]
    fn gate_one_note_scrubs_a_registered_secret_once() {
        use crate::sensitive_data::{SecretCatalog, install_scope, reset_scopes_for_tests};

        struct ScopeReset;

        impl Drop for ScopeReset {
            fn drop(&mut self) {
                crate::sensitive_data::reset_scopes_for_tests();
            }
        }

        const CANARY: &str = "SYNTHETIC_PRESENTATION_NOTE_1455";
        reset_scopes_for_tests();
        let _reset = ScopeReset;
        let dir = tempfile::tempdir().unwrap();
        let workspace = std::fs::canonicalize(dir.path()).unwrap();
        let events = workspace.join("events.jsonl");
        let mut identity = identity(PackSelection::None);
        identity.workspace = workspace.to_string_lossy().into_owned();
        let locator = PackLocator::new(&workspace);
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("SYNTHETIC_API_KEY", CANARY)
            .unwrap();
        install_scope(catalog, Some(&workspace), Some(&events));
        crate::sensitive_data::set_current(None);

        let note = format!("Note: changed model is {CANARY}");
        let rendered = render_gate_one_for_events_with_locale_and_note(
            &identity,
            &locator,
            Some(&events),
            GateOneLocale::Ja,
            Some(&note),
        )
        .unwrap();

        assert!(!rendered.contains(CANARY), "{rendered}");
        assert_eq!(
            rendered.matches(crate::sensitive_data::REDACTED).count(),
            1,
            "{rendered}"
        );
        assert!(
            rendered.contains(&format!(
                "Note: changed model is {}",
                crate::sensitive_data::REDACTED
            )),
            "{rendered}"
        );
    }

    /// Issue #1455 fix4b: a mid-line note containing the locale's request
    /// heading text keeps its bytes.
    /// 注記の行頭の形は守らない：注記はいつも固定の文 `Note: …` で始まり、差し込む値は `display_value` が改行と制御文字を含む名前を置き換えるので、注記の中に新しい行頭はできない。
    #[test]
    fn gate_one_note_mid_line_request_heading_stays_byte_identical() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let identity = identity(PackSelection::None);
        let locator = PackLocator::new(root);
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");

        for locale in [GateOneLocale::Ja, GateOneLocale::En] {
            let heading = locale.copy().request_heading;
            let card =
                render_gate_one_for_events_with_locale(&identity, &locator, Some(&events), locale)
                    .unwrap();
            let note = format!("Note: middle {heading}first  second");
            let with_note = render_gate_one_for_events_with_locale_and_note(
                &identity,
                &locator,
                Some(&events),
                locale,
                Some(&note),
            )
            .unwrap();
            assert_eq!(with_note, format!("{card}\n\n{note}"), "{locale:?}: {note}");
        }
    }
}
