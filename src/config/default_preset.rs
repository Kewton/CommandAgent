//! Effective preset selection, including the top-level `default_preset` key.

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};

use super::{PresetConfig, strip_toml_comment};

pub(crate) fn config_paths(root: &Path) -> Vec<PathBuf> {
    config_paths_with_home(root, home_dir().as_deref())
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

pub(super) fn config_paths_with_home(root: &Path, home: Option<&Path>) -> Vec<PathBuf> {
    let mut paths = vec![
        root.join(".commandagent").join("config.toml"),
        root.join(".anvil").join("config.toml"),
    ];
    if let Some(home) = home {
        paths.push(home.join(".commandagent").join("config.toml"));
        paths.push(home.join(".anvil").join("config.toml"));
    }
    paths
}

pub(crate) fn resolve_effective_preset_name(
    root: &Path,
    cli_preset: Option<&str>,
    no_preset: bool,
) -> anyhow::Result<Option<String>> {
    resolve_effective_preset_name_with_home(root, cli_preset, no_preset, home_dir().as_deref())
}

pub(crate) fn resolve_effective_preset_name_with_home(
    root: &Path,
    cli_preset: Option<&str>,
    no_preset: bool,
    home: Option<&Path>,
) -> anyhow::Result<Option<String>> {
    if no_preset {
        return Ok(None);
    }
    if let Some(name) = cli_preset {
        let name = name.trim();
        return Ok((!name.is_empty()).then_some(name.to_string()));
    }
    for path in config_paths_with_home(root, home) {
        if let Some(name) = top_level_default_preset(&path)? {
            return Ok(Some(name));
        }
    }
    Ok(None)
}

fn top_level_default_preset(path: &Path) -> anyhow::Result<Option<String>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).with_context(|| format!("failed to read {}", path.display())),
    };
    if let Err(error) = text.parse::<toml::Table>() {
        bail!(
            "{}",
            super::validation::invalid_toml_location(path, &text, &error)
        );
    }
    for (index, raw_line) in text.lines().enumerate() {
        let line_no = index + 1;
        super::toml_comment::reject_uninterpretable(path, line_no, raw_line)?;
        let line = strip_toml_comment(raw_line).trim();
        if line.starts_with('[') {
            break;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim() != "default_preset" {
            continue;
        }
        let name = parse_default_preset_value(path, line_no, "default_preset", value.trim())?;
        return Ok(Some(name));
    }
    Ok(None)
}

pub(super) fn parse_default_preset_value(
    path: &Path,
    line_no: usize,
    key: &str,
    value: &str,
) -> anyhow::Result<String> {
    if value.starts_with("\"\"\"") || value.starts_with("'''") {
        bail!(
            "{}:{} {key} expects a quoted single-line string",
            path.display(),
            line_no
        );
    }
    let Some(raw) = value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
    else {
        bail!(
            "{}:{} {key} expects a quoted string",
            path.display(),
            line_no
        );
    };
    let raw = raw.replace("\\\"", "\"").replace("\\\\", "\\");
    if raw.contains('$') {
        bail!(
            "{}:{} {key} expects a literal preset name without variable expansion",
            path.display(),
            line_no
        );
    }
    let name = raw.trim();
    if name.is_empty() {
        bail!("{}:{} {key} must not be empty", path.display(), line_no);
    }
    Ok(name.to_string())
}

pub(super) fn load(
    root: &Path,
    cli_preset: Option<&str>,
    no_preset: bool,
) -> anyhow::Result<Option<PresetConfig>> {
    let name = resolve_effective_preset_name(root, cli_preset, no_preset)?;
    super::resolution::load_named_preset(root, name.as_deref())
}

pub(crate) fn selected_preset_pack(
    root: &Path,
    cli_preset: Option<&str>,
    no_preset: bool,
) -> anyhow::Result<Option<String>> {
    Ok(load(root, cli_preset, no_preset)?.and_then(|preset| preset.pack.map(|value| value.value)))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn preset_api_key_env(
    root: &Path,
    cli_preset: Option<&str>,
    no_preset: bool,
) -> Option<String> {
    let name = load(root, cli_preset, no_preset).ok()??.api_key_env?.value;
    super::validate_api_key_env_name(&name).ok()
}

pub(crate) fn hint_suffix() -> &'static str {
    " (pass --no-preset to ignore default_preset for this invocation)"
}

pub(crate) fn add_hint(error: anyhow::Error, default_preset_active: bool) -> anyhow::Error {
    if default_preset_active {
        anyhow::anyhow!("{error:#}{}", hint_suffix())
    } else {
        error
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use clap::Parser;

    use super::{
        config_paths_with_home, parse_default_preset_value,
        resolve_effective_preset_name_with_home, selected_preset_pack, top_level_default_preset,
    };
    use crate::cli::Cli;
    use crate::config::{Config, Provider};
    use crate::doctor::CheckStatus;

    fn write_config(dir: &Path, body: &str) {
        let path = dir.join(".commandagent").join("config.toml");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    fn write_named_config(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    #[test]
    fn effective_preset_follows_precedence_and_ignores_user_home() {
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let root = workspace.path();
        let user_home = home.path();

        assert_eq!(
            resolve_effective_preset_name_with_home(root, None, false, Some(user_home)).unwrap(),
            None
        );

        write_named_config(
            &user_home.join(".anvil/config.toml"),
            "default_preset = \"home-anvil\"\n",
        );
        assert_eq!(
            resolve_effective_preset_name_with_home(root, None, false, Some(user_home)).unwrap(),
            Some("home-anvil".to_string())
        );

        write_named_config(
            &user_home.join(".commandagent/config.toml"),
            "default_preset = \"home-commandagent\"\n",
        );
        assert_eq!(
            resolve_effective_preset_name_with_home(root, None, false, Some(user_home)).unwrap(),
            Some("home-commandagent".to_string())
        );

        write_named_config(
            &root.join(".anvil/config.toml"),
            "default_preset = \"workspace-anvil\"\n",
        );
        assert_eq!(
            resolve_effective_preset_name_with_home(root, None, false, Some(user_home)).unwrap(),
            Some("workspace-anvil".to_string())
        );

        write_config(root, "default_preset = \"workspace-commandagent\"\n");
        assert_eq!(
            resolve_effective_preset_name_with_home(root, None, false, Some(user_home)).unwrap(),
            Some("workspace-commandagent".to_string())
        );
        assert_eq!(
            resolve_effective_preset_name_with_home(root, Some("explicit"), false, Some(user_home))
                .unwrap(),
            Some("explicit".to_string())
        );
        assert_eq!(
            resolve_effective_preset_name_with_home(root, Some("explicit"), true, Some(user_home))
                .unwrap(),
            None
        );
        assert_eq!(
            resolve_effective_preset_name_with_home(root, Some("   "), false, Some(user_home))
                .unwrap(),
            None
        );
    }

    #[test]
    fn default_preset_applies_from_workspace_and_is_overridden_by_flag_or_no_preset() {
        let dir = tempfile::tempdir().unwrap();
        write_config(
            dir.path(),
            r#"
default_preset = "local"

[preset.local]
provider = "gemini"
model = "gemini-default"
planner_provider = "gemini"
planner_model = "gemini-default"

[preset.other]
provider = "openai"
model = "gpt-5.6-terra"
planner_provider = "openai"
planner_model = "gpt-5.6-terra"

[preset.deferred]
model = "${COMMANDAGENT_ISSUE1355_UNSET_DEFAULT_PRESET}"
"#,
        );
        let cwd = dir.path().to_string_lossy().into_owned();

        let applied = Config::from_cli(Cli::parse_from(["commandagent", "--cwd", &cwd])).unwrap();
        assert_eq!(applied.provider, Provider::Gemini);
        assert_eq!(applied.model, "gemini-default");
        assert_eq!(applied.field_sources.provider, "preset:local");

        let overridden = Config::from_cli(Cli::parse_from([
            "commandagent",
            "--cwd",
            &cwd,
            "--preset",
            "other",
        ]))
        .unwrap();
        assert_eq!(overridden.provider, Provider::Openai);
        assert_eq!(overridden.model, "gpt-5.6-terra");
        assert_eq!(overridden.field_sources.provider, "preset:other");

        let isolated = Config::from_cli(Cli::parse_from([
            "commandagent",
            "--cwd",
            &cwd,
            "--no-preset",
        ]))
        .unwrap();
        assert_eq!(isolated.provider, Provider::Ollama);
        assert_eq!(isolated.field_sources.provider, "default");
    }

    #[test]
    fn overriding_provider_hitting_a_role_conflict_hints_no_preset_and_no_preset_bypasses() {
        let dir = tempfile::tempdir().unwrap();
        write_config(
            dir.path(),
            r#"
default_preset = "local"

[preset.local]
provider = "gemini"
model = "gemini-default"
planner_provider = "gemini"
"#,
        );
        let cwd = dir.path().to_string_lossy().into_owned();

        let error = Config::from_cli(Cli::parse_from([
            "commandagent",
            "--cwd",
            &cwd,
            "--provider",
            "ollama",
            "--model",
            "llama-test",
        ]))
        .expect_err("a differing planner provider needs a planner model");
        let message = format!("{error:#}");
        assert!(message.contains("--planner-model is required"), "{message}");
        assert!(message.contains("--no-preset"), "{message}");

        let planner_override = Config::from_cli(Cli::parse_from([
            "commandagent",
            "--cwd",
            &cwd,
            "--provider",
            "ollama",
            "--model",
            "llama-test",
            "--planner-model",
            "planned-model",
        ]))
        .unwrap();
        assert_eq!(planner_override.provider, Provider::Ollama);
        assert_eq!(planner_override.model, "llama-test");
        assert_eq!(planner_override.planner_provider, Provider::Gemini);
        assert_eq!(planner_override.planner_model, "planned-model");

        let isolated = Config::from_cli(Cli::parse_from([
            "commandagent",
            "--cwd",
            &cwd,
            "--provider",
            "ollama",
            "--model",
            "llama-test",
            "--no-preset",
        ]))
        .unwrap();
        assert_eq!(isolated.provider, Provider::Ollama);
        assert_eq!(isolated.planner_provider, Provider::Ollama);
        assert_eq!(isolated.model, "llama-test");
        assert_eq!(isolated.planner_model, "llama-test");
        assert_eq!(isolated.field_sources.provider, "flag");
        assert_eq!(isolated.field_sources.planner_provider, "default");
    }

    #[test]
    fn missing_default_preset_fails_startup_and_doctor_reports_fail() {
        let dir = tempfile::tempdir().unwrap();
        write_config(dir.path(), "default_preset = \"missing-default\"\n");
        let cwd = dir.path().to_string_lossy().into_owned();
        let state_dir = dir.path().join("state").to_string_lossy().into_owned();

        let error = Config::from_cli(Cli::parse_from([
            "commandagent",
            "--cwd",
            &cwd,
            "--state-dir",
            &state_dir,
        ]))
        .expect_err("a nonexistent default preset must fail explicitly");
        let message = format!("{error:#}");
        assert!(
            message.contains("preset 'missing-default' not found"),
            "{message}"
        );

        let isolated = Config::from_cli(Cli::parse_from([
            "commandagent",
            "--cwd",
            &cwd,
            "--state-dir",
            &state_dir,
            "--no-preset",
        ]))
        .unwrap();
        assert_eq!(isolated.field_sources.provider, "default");

        let doctor_cli = Cli::parse_from([
            "commandagent",
            "--cwd",
            &cwd,
            "--state-dir",
            &state_dir,
            "--doctor",
        ]);
        let report = crate::doctor::diagnose_cli(&doctor_cli).unwrap();
        assert!(report.failed());
        let preset = report
            .checks
            .iter()
            .find(|check| check.id == "config.preset")
            .expect("preset check");
        assert_eq!(preset.status, CheckStatus::Fail);
        assert!(
            preset.message.contains("missing-default"),
            "{}",
            preset.message
        );
    }

    #[test]
    fn default_preset_pack_is_applied_by_cli_pack_and_inspected_by_doctor() {
        let dir = tempfile::tempdir().unwrap();
        let repository = Path::new(env!("CARGO_MANIFEST_DIR"));
        write_config(
            dir.path(),
            &format!(
                r#"
default_preset = "withpack"
extension_root = {:?}

[preset.withpack]
provider = "gemini"
model = "gemini-pack"
planner_provider = "gemini"
planner_model = "gemini-pack"
classifier_provider = "gemini"
classifier_model = "gemini-pack"
context_budget = 4096
chat_timeout_secs = 90
plan_preset = "none"
profile = "data"
narration = "normal"
footer = "on"
stream = "off"
pack = "data-assist@1.0.0"
"#,
                repository.to_string_lossy()
            ),
        );
        let cwd = dir.path().to_string_lossy().into_owned();
        let state_dir = dir.path().join("state").to_string_lossy().into_owned();
        let cli = Cli::parse_from([
            "commandagent",
            "--cwd",
            &cwd,
            "--state-dir",
            &state_dir,
            "--profile",
            "data",
            "--intent",
            "create",
        ]);
        let config = Config::from_cli(cli.clone()).unwrap();
        assert_eq!(
            selected_preset_pack(&config.workspace_root, None, false).unwrap(),
            Some("data-assist@1.0.0".to_string())
        );
        let resolved = crate::cli_pack::resolve(&cli, &config)
            .unwrap()
            .expect("the default preset pack resolves");
        assert_eq!(resolved.id, "data-assist");

        let doctor_cli = Cli::parse_from([
            "commandagent",
            "--cwd",
            &cwd,
            "--state-dir",
            &state_dir,
            "--profile",
            "data",
            "--intent",
            "create",
            "--doctor",
        ]);
        let report = crate::doctor::diagnose_cli(&doctor_cli).unwrap();
        let preset = report
            .checks
            .iter()
            .find(|check| check.id == "config.preset")
            .expect("preset check");
        assert_eq!(preset.status, CheckStatus::Pass);
        assert_eq!(preset.details["name"], "withpack");
        assert_eq!(preset.details["found"], serde_json::json!(true));
        let pack = report
            .checks
            .iter()
            .find(|check| check.id == "pack.selection")
            .expect("pack selection check");
        assert_eq!(pack.status, CheckStatus::Pass, "{}", pack.message);
        assert!(
            pack.message.contains("data-assist@1.0.0"),
            "{}",
            pack.message
        );
    }

    #[test]
    fn config_paths_layers_keep_the_search_order() {
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let paths = config_paths_with_home(workspace.path(), Some(home.path()));
        assert_eq!(
            paths,
            vec![
                workspace.path().join(".commandagent/config.toml"),
                workspace.path().join(".anvil/config.toml"),
                home.path().join(".commandagent/config.toml"),
                home.path().join(".anvil/config.toml"),
            ]
        );
    }

    #[test]
    fn no_preset_conflicts_with_preset_at_parse_time() {
        let error = Cli::try_parse_from(["commandagent", "--preset", "local", "--no-preset"])
            .expect_err("--preset and --no-preset are mutually exclusive");
        assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn default_preset_api_key_env_applies_and_no_preset_skips_lookup() {
        let dir = tempfile::tempdir().unwrap();
        write_config(
            dir.path(),
            r#"
default_preset = "compat"

[preset.compat]
provider = "openai-compatible"
base_url = "http://127.0.0.1:9/v1"
model = "m-1"
api_key_env = "ISSUE1355_DEFAULT_PRESET_KEY"
"#,
        );

        assert_eq!(
            super::preset_api_key_env(dir.path(), None, false),
            Some("ISSUE1355_DEFAULT_PRESET_KEY".to_string())
        );
        assert_eq!(
            super::preset_api_key_env(dir.path(), Some("compat"), false),
            Some("ISSUE1355_DEFAULT_PRESET_KEY".to_string())
        );
        assert_eq!(super::preset_api_key_env(dir.path(), None, true), None);
    }

    #[test]
    fn default_preset_rejects_env_reference_without_echoing_value() {
        let error = parse_default_preset_value(
            Path::new("config.toml"),
            3,
            "default_preset",
            "\"${ISSUE1355_DOCTOR_SECRET}\"",
        )
        .unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("config.toml:3 default_preset"),
            "{message}"
        );
        assert!(message.contains("literal preset name"), "{message}");
        assert!(!message.contains("ISSUE1355_DOCTOR_SECRET"), "{message}");
        assert!(!message.contains("${"), "{message}");
    }

    #[test]
    fn top_level_default_preset_rejects_multiline_strings_and_invalid_toml() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");

        std::fs::write(
            &path,
            "narration = \"\"\"\ndefault_preset = \"injected\"\n\"\"\"\n",
        )
        .unwrap();
        let error = top_level_default_preset(&path).unwrap_err();
        let message = format!("{error:#}");
        assert!(!message.contains("injected"), "{message}");

        std::fs::write(&path, "default_preset = \"\"\"\nlocal\n\"\"\"\n").unwrap();
        let error = top_level_default_preset(&path).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("multi-line"), "{message}");
        assert!(!message.contains("local"), "{message}");

        std::fs::write(&path, "default_preset = \"ok\"\n[unclosed\n").unwrap();
        let error = top_level_default_preset(&path).unwrap_err();
        assert!(
            format!("{error:#}").contains("invalid TOML syntax"),
            "{error:#}"
        );
    }

    #[test]
    fn empty_default_preset_errors_instead_of_falling_back_to_home() {
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        write_named_config(
            &home.path().join(".commandagent/config.toml"),
            "default_preset = \"home-preset\"\n",
        );
        for value in ["\"\"", "\"   \""] {
            write_config(workspace.path(), &format!("default_preset = {value}\n"));
            let error = resolve_effective_preset_name_with_home(
                workspace.path(),
                None,
                false,
                Some(home.path()),
            )
            .expect_err("an empty default_preset must not fall through to HOME");
            let message = format!("{error:#}");
            assert!(message.contains("must not be empty"), "{message}");
            assert!(!message.contains("home-preset"), "{message}");
        }
    }

    #[test]
    fn pack_conflict_hints_no_preset_only_for_default_preset() {
        let dir = tempfile::tempdir().unwrap();
        write_config(
            dir.path(),
            "default_preset = \"withpack\"\n\n[preset.withpack]\npack = \"data-assist@1.0.0\"\n",
        );
        let cwd = dir.path().to_string_lossy().into_owned();

        let from_default = Cli::parse_from(["commandagent", "--cwd", &cwd, "--pack", "acme@1.0.0"]);
        let config = Config::from_cli(from_default.clone()).unwrap();
        let error = crate::cli_pack::resolve(&from_default, &config)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("contradicts preset pack `data-assist@1.0.0`"),
            "{error}"
        );
        assert!(error.contains("--no-preset"), "{error}");

        let explicit = Cli::parse_from([
            "commandagent",
            "--cwd",
            &cwd,
            "--preset",
            "withpack",
            "--pack",
            "acme@1.0.0",
        ]);
        let config = Config::from_cli(explicit.clone()).unwrap();
        let error = crate::cli_pack::resolve(&explicit, &config)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("contradicts preset pack `data-assist@1.0.0`"),
            "{error}"
        );
        assert!(!error.contains("--no-preset"), "{error}");
    }
}
