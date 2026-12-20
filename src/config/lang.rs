use std::path::Path;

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

fn configured(root: &Path) -> anyhow::Result<Option<GateOneLocale>> {
    for path in super::config_paths(root) {
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("failed to read {}", path.display()));
            }
        };
        if let Err(error) = text.parse::<toml::Table>() {
            bail!(
                "{}",
                super::validation::invalid_toml_location(&path, &text, &error)
            );
        }
        let mut found = None;
        for (index, raw_line) in text.lines().enumerate() {
            let line_no = index + 1;
            super::toml_comment::reject_uninterpretable(&path, line_no, raw_line)?;
            let line = super::strip_toml_comment(raw_line).trim();
            if line.starts_with('[') {
                break;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            if key.trim() == "lang" {
                found = Some(parse_value(&path, line_no, key.trim(), value.trim())?);
            }
        }
        let Some(locale) = found else {
            continue;
        };
        for (index, raw_line) in text.lines().enumerate() {
            let line_no = index + 1;
            let line = super::strip_toml_comment(raw_line).trim();
            if line.starts_with('[') {
                break;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim();
            if key != "lang" {
                let _ = super::parse_top_level_key(&path, line_no, key, value.trim());
            }
        }
        return Ok(Some(locale));
    }
    Ok(None)
}

pub(super) fn resolve_with(
    root: &Path,
    cli_lang: Option<LangArg>,
    lc_all: Option<&str>,
    lang: Option<&str>,
) -> anyhow::Result<GateOneLocale> {
    let config = configured(root)?;
    Ok(GateOneLocale::resolve(
        cli_locale(cli_lang),
        config,
        lc_all,
        lang,
    ))
}

pub(super) fn resolve(root: &Path, cli_lang: Option<LangArg>) -> anyhow::Result<GateOneLocale> {
    let lc_all = std::env::var("LC_ALL").ok();
    let lang = std::env::var("LANG").ok();
    resolve_with(root, cli_lang, lc_all.as_deref(), lang.as_deref())
}

pub(super) fn install(locale: GateOneLocale) {
    locale.install();
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use crate::cli::Cli;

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
            resolve_with(dir.path(), None, Some("ja_JP.UTF-8"), Some("ja_JP.UTF-8")).unwrap(),
            GateOneLocale::En
        );
        let cli = parse_cli(&["--lang", "ja"]);
        assert_eq!(
            resolve_with(
                dir.path(),
                cli.lang,
                Some("en_US.UTF-8"),
                Some("en_US.UTF-8")
            )
            .unwrap(),
            GateOneLocale::Ja
        );
    }

    #[test]
    fn invalid_config_lang_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path().join(".commandagent");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(config_dir.join("config.toml"), "lang = \"fr\"\n").unwrap();
        let error = resolve_with(dir.path(), None, None, None).unwrap_err();
        assert!(error.to_string().contains("lang en|ja"), "{error}");
    }

    #[test]
    fn cli_accepts_only_en_and_ja() {
        assert!(parse_cli(&["--lang", "en"]).lang.is_some());
        assert!(parse_cli(&["--lang", "ja"]).lang.is_some());
        assert!(Cli::try_parse_from(["commandagent", "--lang", "fr"]).is_err());
    }

    #[test]
    fn resolved_config_installs_the_cli_or_config_locale() {
        GateOneLocale::Ja.install();
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path().join(".commandagent");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(config_dir.join("config.toml"), "lang = \"en\"\n").unwrap();
        let cwd = dir.path().to_str().unwrap();

        crate::config::Config::from_cli(Cli::parse_from([
            "commandagent",
            "--cwd",
            cwd,
            "--offline",
            "--lang",
            "ja",
        ]))
        .unwrap();
        assert_eq!(GateOneLocale::current(), GateOneLocale::Ja);

        crate::config::Config::from_cli(Cli::parse_from([
            "commandagent",
            "--cwd",
            cwd,
            "--offline",
        ]))
        .unwrap();
        assert_eq!(GateOneLocale::current(), GateOneLocale::En);
        GateOneLocale::Ja.install();
    }
}
