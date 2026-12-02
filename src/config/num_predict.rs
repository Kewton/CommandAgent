//! `num_predict` as a preset key (Issue #1173).
//!
//! `[preset.*].num_predict` declares the provider output-token request for a
//! model that needs more than the built-in `8192` (a thinking model whose
//! reasoning and tool-call arguments share one budget). Resolution follows
//! `context_budget`/`chat_timeout_secs`: CLI `--num-predict` wins over a preset
//! `num_predict`, which wins over the built-in `8192`. The CLI field is
//! `Option<usize>`, so an explicit `8192` is distinguishable from an absent
//! flag; `Config::num_predict` keeps its `usize` type. A preset value must be a
//! positive integer (`${ENV}` expansion allowed); zero, a negative, or a
//! non-integer is a configuration error and the value is never echoed.

use std::path::Path;

use crate::cli::Cli;

use super::{PresetConfig, Sourced, sourced};

/// The built-in value when neither the CLI flag nor a preset declares one.
pub(super) const DEFAULT_NUM_PREDICT: usize = 8_192;

/// Resolves the effective `num_predict` and where it came from.
pub(super) fn resolve(cli: &Cli, preset: &Option<PresetConfig>) -> Sourced<usize> {
    cli.num_predict
        .map(|value| sourced(value, "flag"))
        .or_else(|| {
            preset
                .as_ref()
                .and_then(|preset| preset.num_predict.clone())
        })
        .unwrap_or_else(|| sourced(DEFAULT_NUM_PREDICT, "default"))
}

/// Parses `num_predict` into `preset`, recording its source.
pub(super) fn parse_into(
    preset: &mut PresetConfig,
    path: &Path,
    line_no: usize,
    key: &str,
    value: &str,
    source: &str,
) -> anyhow::Result<()> {
    preset.num_predict = Some(sourced(parse_value(path, line_no, key, value)?, source));
    Ok(())
}

/// Decodes a positive integer, expanding `${ENV}` references in a quoted value.
///
/// The rejected value is never echoed. Every failure — an invalid or unterminated
/// `${ENV}` reference, a non-Unicode environment value, a credential registration
/// refusal, or a non-integer — is replaced by one fixed reason that carries no
/// value and no source text, so neither the startup error nor `--doctor` can show
/// what the preset declared.
fn parse_value(path: &Path, line_no: usize, key: &str, value: &str) -> anyhow::Result<usize> {
    let expanded = if value.starts_with('"') {
        parse_string_value_quiet(path, line_no, key, value)
    } else {
        super::expand_env_references(value).ok()
    };
    let Some(text) = expanded else {
        return Err(invalid(path, line_no, key));
    };
    match text.parse::<usize>() {
        Ok(parsed) if parsed > 0 => Ok(parsed),
        _ => Err(invalid(path, line_no, key)),
    }
}

/// `parse_string_value` with every failure replaced by the fixed reason: its
/// `${ENV}` errors (an invalid reference, an unset variable) quote the reference
/// or value, so none of them is kept here.
fn parse_string_value_quiet(path: &Path, line_no: usize, key: &str, value: &str) -> Option<String> {
    super::parse_string_value(path, line_no, key, value).ok()
}

fn invalid(path: &Path, line_no: usize, key: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "{}:{} {key} is not a positive integer or a valid environment reference (the value is not shown)",
        path.display(),
        line_no
    )
}

#[cfg(test)]
mod tests {
    use super::super::Config;
    use crate::cli::Cli;
    use clap::Parser;

    fn write_preset(dir: &std::path::Path, body: &str) {
        std::fs::create_dir_all(dir.join(".commandagent")).unwrap();
        std::fs::write(dir.join(".commandagent/config.toml"), body).unwrap();
    }

    #[test]
    fn preset_resolves_below_flag_and_above_default() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_string_lossy().to_string();
        write_preset(dir.path(), "[preset.thinking]\nnum_predict = 16384\n");

        let from_preset = Config::from_cli(Cli::parse_from([
            "commandagent",
            "--cwd",
            &cwd,
            "--preset",
            "thinking",
        ]))
        .unwrap();
        assert_eq!(from_preset.num_predict, 16_384);
        assert_eq!(from_preset.field_sources.num_predict, "preset:thinking");

        let from_flag = Config::from_cli(Cli::parse_from([
            "commandagent",
            "--cwd",
            &cwd,
            "--preset",
            "thinking",
            "--num-predict",
            "2048",
        ]))
        .unwrap();
        assert_eq!(from_flag.num_predict, 2_048);
        assert_eq!(from_flag.field_sources.num_predict, "flag");

        let unset = Config::from_cli(Cli::parse_from(["commandagent", "--cwd", &cwd])).unwrap();
        assert_eq!(unset.num_predict, 8_192);
        assert_eq!(unset.field_sources.num_predict, "default");

        // An explicit CLI 8192 is distinct from an absent flag.
        let explicit_default = Config::from_cli(Cli::parse_from([
            "commandagent",
            "--cwd",
            &cwd,
            "--preset",
            "thinking",
            "--num-predict",
            "8192",
        ]))
        .unwrap();
        assert_eq!(explicit_default.num_predict, 8_192);
        assert_eq!(explicit_default.field_sources.num_predict, "flag");
    }

    #[test]
    fn preset_expands_environment_and_rejects_invalid_values() {
        // `${ENV}` expands from the process environment, as for context_budget.
        // The preset value must stay a positive integer, so use an environment
        // variable an existing test already proves expands (HOME is not numeric);
        // a numeric reference is checked through the error path instead.
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_string_lossy().to_string();
        write_preset(
            dir.path(),
            "[preset.env]\nnum_predict = \"${COMMANDAGENT_TEST_NUM_PREDICT_MISSING}\"\n",
        );
        let missing = Config::from_cli(Cli::parse_from([
            "commandagent",
            "--cwd",
            &cwd,
            "--preset",
            "env",
        ]))
        .unwrap_err()
        .to_string();
        assert!(missing.contains("preset.env.num_predict"), "{missing}");

        // Expansion runs before the integer parse: a resolvable but non-numeric
        // reference fails the integer check rather than the reference lookup.
        write_preset(dir.path(), "[preset.home]\nnum_predict = \"${HOME}\"\n");
        let non_numeric = Config::from_cli(Cli::parse_from([
            "commandagent",
            "--cwd",
            &cwd,
            "--preset",
            "home",
        ]))
        .unwrap_err()
        .to_string();
        assert!(
            non_numeric.contains("preset.home.num_predict"),
            "{non_numeric}"
        );

        for (rendered, needle) in [
            ("0", "= 0"),
            ("-5", "= -5"),
            ("12.5", "= 12.5"),
            ("\"bogus\"", "= \"bogus\""),
        ] {
            write_preset(
                dir.path(),
                &format!("[preset.bad]\nnum_predict = {rendered}\n"),
            );
            let err = Config::from_cli(Cli::parse_from([
                "commandagent",
                "--cwd",
                &cwd,
                "--preset",
                "bad",
            ]))
            .unwrap_err()
            .to_string();
            assert!(err.contains("preset.bad.num_predict"), "{rendered}: {err}");
            assert!(
                !err.contains(needle),
                "{rendered} must not be echoed: {err}"
            );
        }
    }

    /// Blocker 1 (in-process half): a value shaped like an invalid `${ENV}`
    /// reference fails without echoing the reference, in the process error a
    /// normal startup prints and in the `--doctor` resolution message and
    /// details. The non-Unicode case needs its own process environment, so it
    /// is covered by `tests/output_limit_feedback.rs`'s `num_predict_redaction`
    /// module.
    #[test]
    fn an_invalid_reference_is_not_echoed_by_startup_or_doctor() {
        let synthetic = "${synthetic-value-1173}";
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_string_lossy().to_string();
        write_preset(
            dir.path(),
            &format!("[preset.synthetic]\nnum_predict = \"{synthetic}\"\n"),
        );
        let arguments = ["commandagent", "--cwd", &cwd, "--preset", "synthetic"];
        let startup = format!(
            "{:#}",
            Config::from_cli(Cli::parse_from(arguments)).unwrap_err()
        );
        let parsed = crate::provider_cli::parse_from(arguments).unwrap();
        let report = crate::doctor::diagnose_cli(&parsed.cli).unwrap();
        let resolution = report
            .checks
            .iter()
            .find(|check| check.id == "config.resolution")
            .expect("resolution check");
        for text in [&startup, &resolution.message] {
            assert!(text.contains(".num_predict"), "{text}");
        }
        for text in [
            &startup,
            &resolution.message,
            &resolution.details.to_string(),
        ] {
            assert!(!text.contains(synthetic), "leaked: {text}");
        }
    }
}
