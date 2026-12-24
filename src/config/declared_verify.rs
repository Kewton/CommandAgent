//! Declared verification commands for existing repositories (Issue #1515).
//!
//! The declaration is recorded separately from any `CompletionContract`. It is
//! built only from the repeatable `--verify-cmd` flag and the selected preset's
//! `verify_commands` key at startup, and is normalized and validated there.

use std::path::Path;

use anyhow::bail;

use crate::cli::{Cli, IntentArg};
use crate::planner::profile::{ProfileId, ProfileInference, infer_profile};

use super::Action;

/// The resolved user-declared verification contract and where it came from.
///
/// An empty `commands` list is the default ("no declaration"), so every
/// existing run keeps identical behavior, events, and Gate 1 cards.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Resolved {
    pub commands: Vec<String>,
    /// `flag`, `preset:<name>`, or empty when there is no declaration.
    pub source: String,
    /// The profile inference the declaration suppressed, when one applied.
    pub suppressed_inference: Option<ProfileInference>,
}

impl Resolved {
    pub fn is_active(&self) -> bool {
        !self.commands.is_empty()
    }

    pub(crate) fn is_flag(&self) -> bool {
        self.source == "flag"
    }

    /// The declaration wording used in refusal messages: the flag name or the
    /// preset name that supplied `verify_commands`.
    pub(crate) fn source_label(&self) -> String {
        if self.is_flag() {
            "--verify-cmd".to_string()
        } else if let Some(name) = self.source.strip_prefix("preset:") {
            format!("preset `{name}` verify_commands")
        } else {
            self.source.clone()
        }
    }

    /// Returns the profile inference this run should use, suppressing it and
    /// recording what was suppressed when a declaration is active.
    pub(crate) fn profile_inference(
        &mut self,
        profile_explicit: bool,
        goal: Option<&str>,
        workspace_root: &Path,
    ) -> Option<ProfileInference> {
        let inferred = if profile_explicit {
            None
        } else {
            infer_profile(goal, workspace_root)
        };
        if self.is_active() {
            self.suppressed_inference = inferred;
            None
        } else {
            inferred
        }
    }

    /// Applies the startup refusals only when a declaration is active.
    pub(crate) fn refuse_if_active(
        &self,
        action: &Action,
        profile: &str,
        profile_explicit: bool,
        intent: Option<IntentArg>,
    ) -> anyhow::Result<()> {
        if self.is_active() {
            refuse_unsupported(action, self, profile, profile_explicit, intent)?;
        }
        Ok(())
    }
}

/// Parses one `[preset.<name>].verify_commands` value from the config line.
///
/// Accepts one quoted command string or a quoted-string array on one line.
/// `${ENV}` references stay literal for the shell (`sh -c`) to expand.
pub(crate) fn parse_preset_commands(
    path: &Path,
    line_no: usize,
    key: &str,
    value: &str,
) -> anyhow::Result<Vec<String>> {
    let table = format!("v = {}", value.trim())
        .parse::<toml::Table>()
        .map_err(|_| {
            anyhow::anyhow!(
                "{}:{} {key} expects a quoted string or an array of quoted command strings",
                path.display(),
                line_no
            )
        })?;
    let parsed = table
        .get("v")
        .cloned()
        .unwrap_or(toml::Value::Boolean(false));
    let raw = match parsed {
        toml::Value::String(command) => vec![command],
        toml::Value::Array(values) => {
            if values.is_empty() {
                bail!(
                    "{}:{} {key} must declare at least one verification command",
                    path.display(),
                    line_no
                );
            }
            values
                .into_iter()
                .map(|entry| match entry {
                    toml::Value::String(command) => Ok(command),
                    _ => bail!(
                        "{}:{} {key} expects an array of quoted command strings",
                        path.display(),
                        line_no
                    ),
                })
                .collect::<anyhow::Result<Vec<_>>>()?
        }
        _ => bail!(
            "{}:{} {key} expects a quoted string or an array of quoted command strings",
            path.display(),
            line_no
        ),
    };
    Ok(raw)
}

/// Resolves the startup declaration from the CLI flag or the selected preset.
pub(crate) fn resolve(
    cli: &Cli,
    workspace_root: &Path,
    action: &Action,
) -> anyhow::Result<Resolved> {
    if !cli.verify_cmd.is_empty() {
        return from_raw(cli.verify_cmd.clone(), "flag");
    }
    if !matches!(
        action,
        Action::Repl
            | Action::Prompt(_)
            | Action::UltraPlanRun(_)
            | Action::PlanRun(_)
            | Action::RunPlan(_)
            | Action::RunUltraPlan(_)
    ) {
        // The preset declaration is not used by this action; decide that
        // before validating its commands or failing on an invalid value.
        return Ok(Resolved::default());
    }
    let Some(name) = super::default_preset::resolve_effective_preset_name(
        workspace_root,
        cli.preset.as_deref(),
        cli.no_preset,
    )?
    else {
        return Ok(Resolved::default());
    };
    let Some((owner, raw)) = resolve_preset_commands(workspace_root, &name, &mut Vec::new())?
    else {
        return Ok(Resolved::default());
    };
    from_raw(raw, &format!("preset:{owner}"))
}

fn resolve_preset_commands(
    root: &Path,
    name: &str,
    chain: &mut Vec<String>,
) -> anyhow::Result<Option<(String, Vec<String>)>> {
    if chain.iter().any(|entry| entry == name) {
        let mut cycle = chain.clone();
        cycle.push(name.to_string());
        bail!("preset inheritance cycle: {}", cycle.join(" -> "));
    }
    chain.push(name.to_string());
    let mut declared = None;
    let mut extends = None;
    for path in super::default_preset::config_paths(root) {
        let Some(file) = super::parse_config_file_if_present(&path, Some(name))? else {
            continue;
        };
        let Some(preset) = file.presets.get(name) else {
            continue;
        };
        if declared.is_none() {
            declared = preset.declared_verify.clone();
        }
        if extends.is_none() {
            extends = preset.extends.as_ref().map(|value| value.value.clone());
        }
        if declared.is_some() {
            break;
        }
    }
    let found = if let Some(commands) = declared {
        Some((name.to_string(), commands))
    } else if let Some(parent) = extends {
        resolve_preset_commands(root, &parent, chain)?
    } else {
        None
    };
    chain.pop();
    Ok(found)
}

fn normalize_declared_command(command: &str) -> anyhow::Result<String> {
    let mut current = command.trim().to_string();
    for _ in 0..8 {
        let next = crate::planner::verify::normalize_planner_verify_command(&current)
            .map_err(|error| anyhow::anyhow!("invalid declared verification command: {error}"))?;
        let [normalized] = next.as_slice() else {
            bail!("invalid declared verification command: must normalize to one command");
        };
        if *normalized == current {
            return Ok(current);
        }
        current = normalized.clone();
    }
    bail!("invalid declared verification command: normalization did not reach a fixed point")
}

fn from_raw(raw: Vec<String>, source: &str) -> anyhow::Result<Resolved> {
    let mut commands = Vec::with_capacity(raw.len());
    for command in raw {
        let command = command.trim();
        if command.is_empty() {
            bail!("declared verification command must not be empty");
        }
        let normalized = normalize_declared_command(command)?;
        crate::planner::verify::validate_verify_command(&normalized)
            .map_err(|error| anyhow::anyhow!("invalid declared verification command: {error}"))?;
        refuse_command_that_runs_nothing(&normalized)?;
        commands.push(normalized);
    }
    if commands.is_empty() {
        return Ok(Resolved::default());
    }
    Ok(Resolved {
        commands,
        source: source.to_string(),
        suppressed_inference: None,
    })
}

/// Refuses commands whose only effect is to report success (R6/H2) at startup.
fn refuse_command_that_runs_nothing(command: &str) -> anyhow::Result<()> {
    let tokens: Vec<String> = command
        .split(|character: char| character.is_whitespace() || matches!(character, ';' | '|' | '&'))
        .map(|token| {
            token
                .trim_matches(|character| matches!(character, '"' | '\'' | '(' | ')'))
                .to_string()
        })
        .filter(|token| !token.is_empty())
        .collect();
    if tokens.is_empty() {
        bail!("declared verification command runs nothing");
    }
    let runs_nothing_tokens = [
        "--collect-only",
        "--no-run",
        "--list",
        "--help",
        "--version",
        "--passWithNoTests",
    ];
    if tokens
        .iter()
        .any(|token| runs_nothing_tokens.iter().any(|blocked| token == blocked))
    {
        bail!("declared verification command runs nothing: `{command}`");
    }
    let first = tokens[0].as_str();
    if matches!(first, "true" | ":" | "echo" | "exit") {
        bail!("declared verification command runs nothing: `{command}`");
    }
    Ok(())
}

/// Applies the startup refusals for combinations where the declaration cannot run.
pub(crate) fn refuse_unsupported(
    action: &Action,
    declared: &Resolved,
    profile: &str,
    profile_explicit: bool,
    intent: Option<IntentArg>,
) -> anyhow::Result<()> {
    let label = declared.source_label();
    if profile_explicit && ProfileId::parse(profile) != ProfileId::Generic {
        bail!(
            "{label} requires the generic profile; an explicit non-generic profile is refused (profile `{profile}`)"
        );
    }
    if matches!(intent, Some(IntentArg::Fix) | Some(IntentArg::Investigate)) {
        bail!("{label} supports only the create route; fix and investigate are refused");
    }
    if let Action::UltraPlanRun(goal) = action
        && intent.is_none()
        && crate::planner::intent::detect_intent(goal) != "create"
    {
        bail!("{label} supports only the create route; fix and investigate are refused");
    }
    let action_name = match action {
        Action::Repl | Action::Prompt(_) | Action::UltraPlanRun(_) => return Ok(()),
        Action::PlanRun(_) => "--plan-run",
        Action::RunPlan(_) => "--run-plan",
        Action::RunUltraPlan(_) => "--run-ultra-plan",
        Action::PlanSteps(_) => "--plan-steps",
        Action::UltraPlan(_) => "--ultra-plan",
        Action::SetupInteractionProbe => "--setup-interaction-probe",
        Action::Runs(_) => "--runs",
        Action::UxDemo => "--ux-demo",
        Action::ModelProbe => "--model-probe",
        Action::Doctor => "--doctor",
        Action::Workflow(_, _) => "--workflow",
    };
    let refused = matches!(
        action,
        Action::PlanRun(_) | Action::RunPlan(_) | Action::RunUltraPlan(_)
    ) || declared.is_flag();
    if refused {
        bail!("{label} is not supported with {action_name}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use crate::cli::Cli;
    use crate::config::{Config, ConfigFieldSources};

    use super::Resolved;

    fn declared_config(root: &std::path::Path) -> Config {
        Config::from_cli(Cli::parse_from([
            "commandagent",
            "--no-preset",
            "--cwd",
            root.to_str().unwrap(),
            "--provider",
            "ollama",
            "--model",
            "m",
            "--planner-provider",
            "ollama",
            "--planner-model",
            "m",
            "--verify-cmd",
            "cargo test",
        ]))
        .unwrap()
    }

    #[test]
    fn normalization_reaches_a_fixed_point_at_startup() {
        let root = tempfile::tempdir().unwrap();
        let config = Config::from_cli(Cli::parse_from([
            "commandagent",
            "--no-preset",
            "--cwd",
            root.path().to_str().unwrap(),
            "--provider",
            "ollama",
            "--model",
            "m",
            "--planner-provider",
            "ollama",
            "--planner-model",
            "m",
            "--verify-cmd",
            "pytest 2>/dev/null || true",
            "--prompt",
            "Create a small app",
        ]))
        .unwrap();
        let stored = config.field_sources.declared_verify.commands.clone();
        assert_eq!(stored, vec!["pytest".to_string()]);
        assert_eq!(
            crate::planner::verify::normalize_planner_verify_command(&stored[0]).unwrap(),
            stored
        );
    }

    #[test]
    fn declaration_survives_config_clones_and_resuming() {
        let root = tempfile::tempdir().unwrap();
        let config = declared_config(root.path());
        let expected = config.field_sources.declared_verify.clone();
        assert!(expected.is_active());

        let cloned = config.clone();
        assert_eq!(cloned.field_sources.declared_verify, expected);

        let mut worker = cloned.clone();
        worker.profile = "junk".to_string();
        worker.action = crate::config::Action::UltraPlanRun("goal".to_string());
        assert_eq!(worker.field_sources.declared_verify, expected);

        let resuming = crate::planner::structured_stages::config_resuming(&cloned, "run-123");
        assert_eq!(resuming.field_sources.declared_verify, expected);

        let fresh = Resolved {
            commands: expected.commands.clone(),
            source: expected.source.clone(),
            suppressed_inference: None,
        };
        let sources = ConfigFieldSources {
            declared_verify: fresh.clone(),
            ..ConfigFieldSources::default()
        };
        assert_eq!(sources.declared_verify, fresh);
    }
}
