use std::path::{Path, PathBuf};

use anyhow::{Context, bail};

use crate::cli::LangArg;
use crate::tui::boundary_shell::locale::GateOneLocale;

pub(super) fn parse_value(
    path: &Path,
    line_no: usize,
    key: &str,
    value: &str,
) -> anyhow::Result<GateOneLocale> {
    let value = super::parse_string_value(path, line_no, key, value)?;
    GateOneLocale::from_config_value(&value)
        .ok_or_else(|| anyhow::anyhow!("{}:{} {key} expects lang en|ja", path.display(), line_no))
}

fn cli_locale(lang: Option<LangArg>) -> Option<GateOneLocale> {
    lang.map(|lang| match lang {
        LangArg::En => GateOneLocale::En,
        LangArg::Ja => GateOneLocale::Ja,
    })
}

fn declares_lang(paths: &[PathBuf]) -> anyhow::Result<bool> {
    for path in paths {
        let path = path.as_path();
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("failed to read {}", path.display()));
            }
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
            let line = super::strip_toml_comment(raw_line).trim();
            if line.starts_with('[') {
                break;
            }
            if let Some((key, _)) = line.split_once('=')
                && key.trim() == "lang"
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[cfg(test)]
fn configured_with_paths(paths: &[PathBuf]) -> anyhow::Result<Option<GateOneLocale>> {
    if !declares_lang(paths)? {
        return Ok(None);
    }
    Ok(super::read_top_level_key_with_paths(paths, "lang", parse_value)?.map(|value| value.value))
}

fn configured(root: &Path) -> anyhow::Result<Option<GateOneLocale>> {
    if !declares_lang(&super::config_paths(root))? {
        return Ok(None);
    }
    Ok(super::read_top_level_key(root, "lang", parse_value)?.map(|value| value.value))
}

pub(super) fn resolve_with(
    root: &Path,
    cli_lang: Option<LangArg>,
    lc_all: Option<&str>,
    lc_messages: Option<&str>,
    lang: Option<&str>,
) -> anyhow::Result<GateOneLocale> {
    let config = configured(root)?;
    Ok(GateOneLocale::resolve(
        cli_locale(cli_lang),
        config,
        lc_all,
        lc_messages,
        lang,
    ))
}

#[cfg(test)]
pub(super) fn resolve_with_home(
    root: &Path,
    home: Option<&Path>,
    cli_lang: Option<LangArg>,
    lc_all: Option<&str>,
    lc_messages: Option<&str>,
    lang: Option<&str>,
) -> anyhow::Result<GateOneLocale> {
    let paths = super::default_preset::config_paths_with_home(root, home);
    let config = configured_with_paths(&paths)?;
    Ok(GateOneLocale::resolve(
        cli_locale(cli_lang),
        config,
        lc_all,
        lc_messages,
        lang,
    ))
}

pub(crate) fn resolve(root: &Path, cli_lang: Option<LangArg>) -> anyhow::Result<GateOneLocale> {
    let lc_all = std::env::var("LC_ALL").ok();
    let lc_messages = std::env::var("LC_MESSAGES").ok();
    let lang = std::env::var("LANG").ok();
    resolve_with(
        root,
        cli_lang,
        lc_all.as_deref(),
        lc_messages.as_deref(),
        lang.as_deref(),
    )
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use crate::cli::{Cli, LangArg};

    use super::*;

    fn parse_cli(extra: &[&str]) -> Cli {
        let mut args = vec!["commandagent"];
        args.extend_from_slice(extra);
        Cli::parse_from(args)
    }

    #[test]
    fn config_value_is_read_from_the_workspace_and_cli_wins() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path().join(".commandagent");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(config_dir.join("config.toml"), "lang = \"en\"\n").unwrap();

        assert_eq!(
            resolve_with(
                dir.path(),
                None,
                Some("ja_JP.UTF-8"),
                None,
                Some("ja_JP.UTF-8")
            )
            .unwrap(),
            GateOneLocale::En
        );
        let cli = parse_cli(&["--lang", "ja"]);
        assert_eq!(
            resolve_with(
                dir.path(),
                cli.lang,
                Some("en_US.UTF-8"),
                None,
                Some("en_US.UTF-8")
            )
            .unwrap(),
            GateOneLocale::Ja
        );
    }

    #[test]
    fn environment_resolution_defaults_to_english_and_uses_lc_messages() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            resolve_with(dir.path(), None, None, None, None).unwrap(),
            GateOneLocale::En
        );
        assert_eq!(
            resolve_with(
                dir.path(),
                None,
                Some("C.UTF-8"),
                Some("ja_JP.UTF-8"),
                Some("ja_JP.UTF-8")
            )
            .unwrap(),
            GateOneLocale::En
        );
        assert_eq!(
            resolve_with(
                dir.path(),
                None,
                None,
                Some("ja_JP.UTF-8"),
                Some("en_US.UTF-8")
            )
            .unwrap(),
            GateOneLocale::Ja
        );
        assert_eq!(
            resolve_with(dir.path(), None, None, None, Some("ja_JP.UTF-8")).unwrap(),
            GateOneLocale::Ja
        );
        assert_eq!(
            resolve_with(
                dir.path(),
                Some(LangArg::En),
                Some("ja_JP.UTF-8"),
                Some("ja_JP.UTF-8"),
                Some("ja_JP.UTF-8")
            )
            .unwrap(),
            GateOneLocale::En
        );
    }

    #[test]
    fn invalid_config_lang_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path().join(".commandagent");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(config_dir.join("config.toml"), "lang = \"fr\"\n").unwrap();
        let error = resolve_with(dir.path(), None, None, None, None).unwrap_err();
        assert!(error.to_string().contains("lang en|ja"), "{error}");
    }

    #[test]
    fn invalid_config_lang_is_refused_even_when_cli_overrides() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path().join(".commandagent");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(config_dir.join("config.toml"), "lang = \"fr\"\n").unwrap();
        let error = resolve_with(dir.path(), Some(LangArg::En), None, None, None).unwrap_err();
        assert!(error.to_string().contains("lang en|ja"), "{error}");

        let cwd = dir.path().to_str().unwrap();
        let error = crate::config::Config::from_cli(Cli::parse_from([
            "commandagent",
            "--cwd",
            cwd,
            "--offline",
            "--lang",
            "en",
        ]))
        .unwrap_err();
        assert!(error.to_string().contains("lang en|ja"), "{error}");
    }

    #[test]
    fn cli_accepts_only_en_and_ja() {
        assert!(parse_cli(&["--lang", "en"]).lang.is_some());
        assert!(parse_cli(&["--lang", "ja"]).lang.is_some());
        assert!(Cli::try_parse_from(["commandagent", "--lang", "fr"]).is_err());
    }

    #[test]
    fn separated_home_layers_prefer_the_workspace_and_fall_back_to_home() {
        let work = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let home_config = home.path().join(".commandagent");
        std::fs::create_dir_all(&home_config).unwrap();
        std::fs::write(home_config.join("config.toml"), "lang = \"en\"\n").unwrap();

        assert_eq!(
            resolve_with_home(
                work.path(),
                Some(home.path()),
                None,
                Some("ja_JP.UTF-8"),
                None,
                Some("ja_JP.UTF-8")
            )
            .unwrap(),
            GateOneLocale::En
        );

        let work_config = work.path().join(".anvil");
        std::fs::create_dir_all(&work_config).unwrap();
        std::fs::write(work_config.join("config.toml"), "lang = \"ja\"\n").unwrap();
        assert_eq!(
            resolve_with_home(
                work.path(),
                Some(home.path()),
                None,
                Some("en_US.UTF-8"),
                None,
                Some("en_US.UTF-8")
            )
            .unwrap(),
            GateOneLocale::Ja
        );
    }
}
