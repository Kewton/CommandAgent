//! The preset `ollama_host` key: parsing, validation, and resolution.
//!
//! Issue #1457. A preset may carry an Ollama base URL so a later start without
//! `--ollama-host` still reaches a non-default Ollama host. Precedence is
//! explicit `--ollama-host` > selected preset `ollama_host` > built-in default.
//! A preset whose roles use no `ollama` provider keeps the string syntax check
//! only and ignores the value, as `base_url` does for non-`openai-compatible`
//! presets. Validation errors never echo a value, including one expanded from
//! `${ENV}`.

use std::path::Path;

use anyhow::{Context, bail};

use crate::cli::Cli;

use super::{PresetConfig, parse_string_value, sourced};

/// The Ollama base URL assumed when neither the flag nor a preset names one.
pub(crate) const DEFAULT_OLLAMA_HOST: &str = "http://localhost:11434";
const MAX_OLLAMA_HOST_BYTES: usize = 2048;

fn is_allowed_base_url_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'.' | b':' | b'/' | b'-' | b'_' | b'~' | b'%' | b'[' | b']'
        )
}

/// Validate a raw Ollama base URL and return its normalized form. The checks
/// run on the raw string first so characters the URL parser would silently
/// strip are refused. No error includes the value.
pub(crate) fn normalize(value: &str) -> anyhow::Result<String> {
    if value.len() > MAX_OLLAMA_HOST_BYTES {
        bail!("ollama_host must be at most {MAX_OLLAMA_HOST_BYTES} bytes");
    }
    let trimmed = value.trim_end_matches('/');
    if trimmed.is_empty() {
        bail!("ollama_host must not be empty");
    }
    let normalized = trimmed.strip_suffix("/v1").unwrap_or(trimmed);
    let normalized = normalized.trim_end_matches('/');
    let parsed = reqwest::Url::parse(normalized)
        .map_err(|_| anyhow::anyhow!("ollama_host must be an http or https base URL"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        bail!("ollama_host must use http or https");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("ollama_host must not contain credentials");
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        bail!("ollama_host must not contain a query or fragment");
    }
    if !value.bytes().all(is_allowed_base_url_byte) {
        bail!("ollama_host must be an http or https base URL");
    }
    Ok(normalized.to_string())
}

/// Parses the preset key and records its source. The value-shape checks are
/// deferred to [`resolve`], which knows whether any role uses `ollama`.
pub(super) fn parse(
    preset: &mut PresetConfig,
    path: &Path,
    line_no: usize,
    name: &str,
    value: &str,
    source: &str,
) -> anyhow::Result<()> {
    let key = format!("preset.{name}.ollama_host");
    preset.ollama_host = Some(sourced(
        parse_string_value(path, line_no, &key, value)?,
        source,
    ));
    Ok(())
}

/// Inherit the key from an `extends` parent when the child does not set it.
pub(super) fn merge_inherited(target: &mut PresetConfig, source: &PresetConfig) {
    if target.ollama_host.is_none() {
        target.ollama_host = source.ollama_host.clone();
    }
}

/// Explicit `--ollama-host` > selected preset `ollama_host` > built-in default.
/// The preset value is validated and normalized only when at least one role
/// uses `ollama`; otherwise it is ignored after the parse-time string check.
pub(super) fn resolve(
    cli: &Cli,
    preset: &Option<PresetConfig>,
    any_ollama_role: bool,
) -> anyhow::Result<String> {
    if let Some(host) = cli.ollama_host.as_deref() {
        return Ok(host.to_string());
    }
    if any_ollama_role
        && let Some(declared) = preset
            .as_ref()
            .and_then(|preset| preset.ollama_host.as_ref())
    {
        return normalize(&declared.value)
            .with_context(|| format!("preset ollama_host (from {})", declared.source));
    }
    Ok(DEFAULT_OLLAMA_HOST.to_string())
}

/// Returns the detected base when it differs from the built-in default, for a
/// `PresetDraft` that will write `ollama_host = "<normalized>"`.
pub(crate) fn non_default(value: Option<&str>) -> Option<String> {
    let value = value?;
    let is_default = normalize(value)
        .map(|normalized| normalized == DEFAULT_OLLAMA_HOST)
        .unwrap_or(false);
    (!is_default).then(|| value.to_string())
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;
    use crate::config::{Config, PresetConfig, Provider};

    const CHILD_ENV: &str = "COMMANDAGENT_TEST_OLLAMA_HOST_CHILD";
    const SCENARIO_ENV: &str = "COMMANDAGENT_TEST_OLLAMA_HOST_SCENARIO";
    const SECRET_ENV: &str = "COMMANDAGENT_TEST_OLLAMA_HOST_URL";

    fn cli(extra: &[&str]) -> Cli {
        let mut arguments = vec!["commandagent"];
        arguments.extend_from_slice(extra);
        Cli::parse_from(arguments)
    }

    fn run_child(scenario: &str, extra_env: &[(&str, &str)]) {
        let home = tempfile::tempdir().expect("home");
        let (_, module) = module_path!().split_once("::").expect("module path");
        let mut command = std::process::Command::new(std::env::current_exe().expect("test binary"));
        command
            .args([
                "--exact",
                &format!("{module}::resolution_child"),
                "--nocapture",
            ])
            .env_clear()
            .env("HOME", home.path())
            .env("TMPDIR", std::env::temp_dir())
            .env(CHILD_ENV, "1")
            .env(SCENARIO_ENV, scenario)
            .envs(extra_env.iter().copied());
        let output = command.output().expect("spawn child test");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn resolution_child() {
        if std::env::var_os(CHILD_ENV).is_none() {
            return;
        }
        let scenario = std::env::var(SCENARIO_ENV).expect("scenario");
        let workspace = tempfile::tempdir().expect("workspace");
        let config_dir = workspace.path().join(".commandagent");
        std::fs::create_dir_all(&config_dir).expect("config dir");
        let config_path = config_dir.join("config.toml");
        let run = |extra: &[&str]| -> anyhow::Result<Config> {
            let mut arguments = vec![
                "commandagent".to_string(),
                "--cwd".to_string(),
                workspace.path().to_string_lossy().into_owned(),
            ];
            arguments.extend(extra.iter().map(|argument| argument.to_string()));
            Config::from_cli(Cli::parse_from(arguments))
        };
        let resolve = |extra: &[&str]| -> Config { run(extra).expect("config resolves") };
        match scenario.as_str() {
            "preset_applies" => {
                std::fs::write(
                    &config_path,
                    "default_preset = \"default\"\n\n[preset.default]\nprovider = \"ollama\"\nmodel = \"m\"\nollama_host = \"http://127.0.0.1:18011/\"\n",
                )
                .unwrap();
                let config = resolve(&[]);
                assert_eq!(config.provider, Provider::Ollama);
                assert_eq!(config.ollama_host, "http://127.0.0.1:18011");
            }
            "cli_overrides" => {
                std::fs::write(
                    &config_path,
                    "default_preset = \"default\"\n\n[preset.default]\nprovider = \"ollama\"\nmodel = \"m\"\nollama_host = \"http://127.0.0.1:18011\"\n",
                )
                .unwrap();
                let config = resolve(&["--ollama-host", "http://127.0.0.1:18022"]);
                assert_eq!(config.provider, Provider::Ollama);
                assert_eq!(config.ollama_host, "http://127.0.0.1:18022");
            }
            "default" => {
                std::fs::write(
                    &config_path,
                    "default_preset = \"default\"\n\n[preset.default]\nprovider = \"ollama\"\nmodel = \"m\"\n",
                )
                .unwrap();
                assert_eq!(resolve(&[]).ollama_host, DEFAULT_OLLAMA_HOST);
            }
            "unused_preset" => {
                std::fs::write(
                    &config_path,
                    "default_preset = \"default\"\n\n[preset.default]\nprovider = \"openai\"\nmodel = \"gpt-test\"\nollama_host = \"http://user:secret@127.0.0.1:11434\"\n",
                )
                .unwrap();
                let config = resolve(&[]);
                assert_eq!(config.provider, Provider::Openai);
                assert_eq!(config.ollama_host, DEFAULT_OLLAMA_HOST);
            }
            "invalid" => {
                for (host, needle) in [
                    ("http://user:secret@127.0.0.1:11434", "credentials"),
                    ("http://127.0.0.1:11434?token=secret", "query or fragment"),
                    (
                        "http://127.0.0.1:11434#secret-fragment",
                        "query or fragment",
                    ),
                    ("ftp://127.0.0.1:11434", "http or https"),
                ] {
                    std::fs::write(
                        &config_path,
                        format!(
                            "default_preset = \"default\"\n\n[preset.default]\nprovider = \"ollama\"\nmodel = \"m\"\nollama_host = \"{host}\"\n"
                        ),
                    )
                    .unwrap();
                    let error = format!("{:#}", run(&[]).expect_err(host));
                    assert!(error.contains(needle), "{error}");
                    assert!(!error.contains("secret"), "{error}");
                }
            }
            "invalid_env" => {
                let secret = std::env::var(SECRET_ENV).expect("secret env");
                std::fs::write(
                    &config_path,
                    format!(
                        "default_preset = \"default\"\n\n[preset.default]\nprovider = \"ollama\"\nmodel = \"m\"\nollama_host = \"${{{SECRET_ENV}}}\"\n"
                    ),
                )
                .unwrap();
                let error = format!("{:#}", run(&[]).expect_err("invalid env host"));
                assert!(error.contains("credentials"), "{error}");
                assert!(!error.contains(&secret), "{error}");
            }
            "unused_syntax" => {
                std::fs::write(
                    &config_path,
                    "default_preset = \"default\"\n\n[preset.default]\nprovider = \"openai\"\nmodel = \"gpt-test\"\nollama_host = \"not a url\"\n",
                )
                .unwrap();
                let config = resolve(&[]);
                assert_eq!(config.ollama_host, DEFAULT_OLLAMA_HOST);
                std::fs::write(
                    &config_path,
                    "default_preset = \"default\"\n\n[preset.default]\nprovider = \"openai\"\nmodel = \"gpt-test\"\nollama_host = 123\n",
                )
                .unwrap();
                let error = format!("{:#}", run(&[]).expect_err("unquoted host"));
                assert!(error.contains("quoted string"), "{error}");
            }
            other => panic!("unknown scenario {other}"),
        }
    }

    #[test]
    fn preset_host_applies_and_cli_overrides_it() {
        for scenario in [
            "preset_applies",
            "cli_overrides",
            "default",
            "unused_preset",
        ] {
            run_child(scenario, &[]);
        }
    }

    #[test]
    fn invalid_preset_hosts_are_refused_without_echoing_values() {
        run_child("invalid", &[]);
        run_child(
            "invalid_env",
            &[(SECRET_ENV, "http://user:SECRET1457@127.0.0.1:11434")],
        );
    }

    #[test]
    fn unused_preset_host_is_checked_only_for_string_syntax() {
        run_child("unused_syntax", &[]);
    }

    #[test]
    fn normalize_strips_a_trailing_slash_and_v1() {
        assert_eq!(
            normalize("http://127.0.0.1:11434/").unwrap(),
            "http://127.0.0.1:11434"
        );
        assert_eq!(
            normalize("https://ollama.example.test/v1").unwrap(),
            "https://ollama.example.test"
        );
    }

    #[test]
    fn normalize_strips_a_double_slash_before_v1() {
        assert_eq!(
            normalize("http://127.0.0.1:18011//v1").unwrap(),
            "http://127.0.0.1:18011"
        );
    }

    #[test]
    fn normalize_enforces_the_byte_limit_without_echoing_the_value() {
        let base = "http://127.0.0.1:11434/";
        let exact = format!("{base}{}", "a".repeat(2048 - base.len()));
        assert_eq!(exact.len(), 2048);
        assert_eq!(
            normalize(&exact).expect("exactly 2048 bytes passes").len(),
            2048
        );
        let over = format!("{base}{}", "a".repeat(2049 - base.len()));
        assert_eq!(over.len(), 2049);
        let error = format!("{:#}", normalize(&over).expect_err("2049 bytes fails"));
        assert!(error.contains("2048 bytes"), "{error}");
        assert!(!error.contains("http://"), "{error}");
        assert!(!error.contains(&"a".repeat(64)), "{error}");
    }

    #[test]
    fn normalize_keeps_ipv6_and_path_urls_unchanged() {
        assert_eq!(
            normalize("http://[::1]:11434").unwrap(),
            "http://[::1]:11434"
        );
        assert_eq!(
            normalize("http://127.0.0.1:18011/ollama").unwrap(),
            "http://127.0.0.1:18011/ollama"
        );
    }

    #[test]
    fn normalize_refuses_unsafe_or_non_http_values_without_echoing_them() {
        for (value, needle) in [
            ("http://user:secret@127.0.0.1:11434", "credentials"),
            ("http://127.0.0.1:11434?token=secret", "query or fragment"),
            ("http://127.0.0.1:11434#secret", "query or fragment"),
            ("ftp://127.0.0.1:11434", "http or https"),
            ("not a url", "http or https"),
            ("", "must not be empty"),
        ] {
            let error = format!("{:#}", normalize(value).expect_err(value));
            assert!(error.contains(needle), "{error}");
            assert!(!error.contains("secret"), "{error}");
        }
    }

    #[test]
    fn resolve_precedence_is_cli_preset_default() {
        let preset = Some(PresetConfig {
            ollama_host: Some(sourced(
                "http://127.0.0.1:12345".to_string(),
                "preset:custom",
            )),
            ..PresetConfig::default()
        });
        assert_eq!(
            resolve(
                &cli(&["--ollama-host", "http://127.0.0.1:1"]),
                &preset,
                true
            )
            .unwrap(),
            "http://127.0.0.1:1"
        );
        assert_eq!(
            resolve(&cli(&[]), &preset, true).unwrap(),
            "http://127.0.0.1:12345"
        );
        assert_eq!(
            resolve(&cli(&[]), &preset, false).unwrap(),
            DEFAULT_OLLAMA_HOST
        );
        assert_eq!(
            resolve(&cli(&[]), &None, true).unwrap(),
            DEFAULT_OLLAMA_HOST
        );
    }
}
