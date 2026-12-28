use std::ffi::{OsStr, OsString};

use clap::builder::{EnumValueParser, PossibleValue, TypedValueParser};
use clap::error::{ContextKind, ContextValue};
use clap::{Arg, CommandFactory, FromArgMatches, ValueEnum};

use crate::cli::{Cli, ProviderArg};
use crate::config::ProviderCliOptions;

const OPENAI_COMPATIBLE: &str = "openai-compatible";

#[derive(Debug, Clone)]
pub struct ParsedCli {
    pub cli: Cli,
    pub provider_options: ProviderCliOptions,
}

#[derive(Clone, Debug)]
struct ProviderValueParser;

impl TypedValueParser for ProviderValueParser {
    type Value = ProviderArg;

    fn parse_ref(
        &self,
        command: &clap::Command,
        argument: Option<&clap::Arg>,
        value: &OsStr,
    ) -> Result<Self::Value, clap::Error> {
        if value == OPENAI_COMPATIBLE {
            return Ok(ProviderArg::LmStudio);
        }
        match EnumValueParser::<ProviderArg>::new().parse_ref(command, argument, value) {
            Ok(value) => Ok(value),
            Err(mut error) => {
                augment_possible_values(&mut error);
                Err(error)
            }
        }
    }

    fn possible_values(&self) -> Option<Box<dyn Iterator<Item = PossibleValue> + '_>> {
        let mut values = ProviderArg::value_variants()
            .iter()
            .filter_map(clap::ValueEnum::to_possible_value)
            .collect::<Vec<_>>();
        values.push(PossibleValue::new(OPENAI_COMPATIBLE));
        Some(Box::new(values.into_iter()))
    }
}

/// Report the generic `openai-compatible` value in an invalid-value error.
///
/// `EnumValueParser` builds its candidate list from [`ProviderArg`], which has
/// four built-in variants, so an invalid `--provider` value would otherwise
/// omit `openai-compatible`. Only the rendered candidate list is extended; the
/// error kind, message, and exit code keep the parser's behavior.
fn augment_possible_values(error: &mut clap::Error) {
    let Some(ContextValue::Strings(mut values)) = error.remove(ContextKind::ValidValue) else {
        return;
    };
    if !values.iter().any(|value| value == OPENAI_COMPATIBLE) {
        values.push(OPENAI_COMPATIBLE.to_string());
    }
    error.insert(ContextKind::ValidValue, ContextValue::Strings(values));
}

pub fn command() -> clap::Command {
    Cli::command()
        .mut_arg("provider", |argument| {
            argument.value_parser(ProviderValueParser)
        })
        .mut_arg("planner_provider", |argument| {
            argument.value_parser(ProviderValueParser)
        })
        .arg(
            Arg::new("base_url")
                .long("base-url")
                .value_name("URL")
                .hide_short_help(true)
                .help_heading("Models and Providers")
                .help("Set the base URL for the generic OpenAI-compatible provider; an optional trailing `/v1` is normalized."),
        )
        .arg(
            Arg::new("api_key_env")
                .long("api-key-env")
                .value_name("NAME")
                .hide_short_help(true)
                .help_heading("Models and Providers")
                .help("Read an optional OpenAI-compatible bearer token from this process-environment variable."),
        )
}

fn parse_command() -> clap::Command {
    let mut command = command()
        .after_help("Run 'commandagent --help' for all options.")
        .after_long_help("");
    command.build();
    command
        .mut_arg("help", |argument| argument.help_heading("Help"))
        .mut_arg("version", |argument| argument.help_heading("Help"))
}

pub fn parse() -> ParsedCli {
    match parse_from(std::env::args_os()) {
        Ok(parsed) => parsed,
        Err(error) => crate::exit_with_redacted_clap_error(error, &parse_command()),
    }
}

pub fn parse_from<I, T>(arguments: I) -> Result<ParsedCli, clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let arguments = arguments.into_iter().map(Into::into).collect::<Vec<_>>();
    let mut matches = parse_command().try_get_matches_from(arguments)?;
    let executor_openai_compatible = matches_provider(&matches, "provider", OPENAI_COMPATIBLE);
    let planner_openai_compatible =
        matches_provider(&matches, "planner_provider", OPENAI_COMPATIBLE);
    let base_url = matches.remove_one::<String>("base_url");
    let api_key_env = matches.remove_one::<String>("api_key_env");
    let cli = Cli::from_arg_matches_mut(&mut matches)?;
    Ok(ParsedCli {
        cli,
        provider_options: ProviderCliOptions {
            executor_openai_compatible,
            planner_openai_compatible,
            base_url,
            api_key_env,
        },
    })
}

fn matches_provider(matches: &clap::ArgMatches, id: &str, expected: &str) -> bool {
    matches
        .get_raw(id)
        .and_then(|mut values| values.next_back())
        .is_some_and(|value| value == expected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_generic_provider_and_leaf_arguments_without_changing_cli_type() {
        let parsed = parse_from([
            "commandagent",
            "--provider",
            OPENAI_COMPATIBLE,
            "--planner-provider=openai-compatible",
            "--base-url",
            "http://127.0.0.1:8000/v1",
            "--api-key-env",
            "VLLM_API_KEY",
        ])
        .unwrap();

        assert_eq!(parsed.cli.provider, Some(ProviderArg::LmStudio));
        assert_eq!(parsed.cli.planner_provider, Some(ProviderArg::LmStudio));
        assert!(parsed.provider_options.executor_openai_compatible);
        assert!(parsed.provider_options.planner_openai_compatible);
        assert_eq!(
            parsed.provider_options.base_url.as_deref(),
            Some("http://127.0.0.1:8000/v1")
        );
        assert_eq!(
            parsed.provider_options.api_key_env.as_deref(),
            Some("VLLM_API_KEY")
        );
    }

    #[test]
    fn augmented_help_lists_generic_provider_arguments() {
        let help = command().render_long_help().to_string();
        for expected in [OPENAI_COMPATIBLE, "--base-url", "--api-key-env"] {
            assert!(help.contains(expected), "missing {expected} in {help}");
        }
    }

    #[test]
    fn invalid_provider_error_lists_generic_candidate() {
        for flag in ["--provider", "--planner-provider"] {
            let error = parse_from(["commandagent", flag, "not-a-provider"]).unwrap_err();
            assert_eq!(error.kind(), clap::error::ErrorKind::InvalidValue);
            assert_eq!(error.exit_code(), 2);
            let rendered = error.to_string();
            assert!(
                rendered.contains("invalid value 'not-a-provider'"),
                "{rendered}"
            );
            for candidate in [
                "ollama",
                "lm-studio",
                "openai",
                "gemini",
                "anthropic",
                OPENAI_COMPATIBLE,
            ] {
                assert!(
                    rendered.contains(candidate),
                    "missing {candidate}: {rendered}"
                );
            }
        }
    }
}
