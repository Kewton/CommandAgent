use std::ffi::{OsStr, OsString};

use clap::builder::{EnumValueParser, PossibleValue, TypedValueParser};
use clap::error::{ContextKind, ContextValue, ErrorKind};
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
    let mut command = parse_command();
    let mut matches = command.try_get_matches_from_mut(arguments.iter().cloned())?;
    let executor_openai_compatible = matches_provider(&matches, "provider", OPENAI_COMPATIBLE);
    let planner_openai_compatible =
        matches_provider(&matches, "planner_provider", OPENAI_COMPATIBLE);
    let base_url = matches.remove_one::<String>("base_url");
    let api_key_env = matches.remove_one::<String>("api_key_env");
    let cli = Cli::from_arg_matches_mut(&mut matches)?;
    refuse_option_after_goal(&mut command, &arguments, cli.goal.len())?;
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

/// Refuse a known option written after the first goal word and before `--`.
///
/// The goal takes every later token (`trailing_var_arg`), so such an option
/// would silently become goal text. It is refused rather than applied, because
/// goal text must never turn an option such as `--yes` on.
fn refuse_option_after_goal(
    command: &mut clap::Command,
    arguments: &[OsString],
    goal_len: usize,
) -> Result<(), clap::Error> {
    // The goal is the tail of the raw arguments. `Cli::goal` drops a `--`
    // written before the first goal word, so look for it in the raw arguments.
    let goal_start = arguments.len() - goal_len;
    let end = arguments
        .iter()
        .position(|argument| argument == "--")
        .unwrap_or(arguments.len());
    let option = arguments
        .get(goal_start..end)
        .unwrap_or_default()
        .iter()
        .find_map(|argument| known_option(command, argument.to_str()?));
    let Some(option) = option else {
        return Ok(());
    };
    Err(command.error(
        ErrorKind::ArgumentConflict,
        format!(
            "`{option}` was written after the first goal word, so it would become goal text \
             instead of taking effect\n\n\
             Put every option before the goal:\n  commandagent [OPTIONS] <GOAL>...\n\
             If `{option}` is part of the goal text, write `--` before the goal:\n  \
             commandagent [OPTIONS] -- <GOAL>..."
        ),
    ))
}

/// The spelling of the option of `command` that `token` would be, if any. The
/// attached value is not returned, so it never reaches the error message.
fn known_option(command: &clap::Command, token: &str) -> Option<String> {
    if let Some(long) = token.strip_prefix("--") {
        let name = long.split_once('=').map_or(long, |(name, _)| name);
        return command
            .get_arguments()
            .any(|argument| {
                argument.get_long() == Some(name)
                    || argument
                        .get_all_aliases()
                        .is_some_and(|aliases| aliases.contains(&name))
            })
            .then(|| format!("--{name}"));
    }
    let cluster = token.strip_prefix('-')?;
    let find_short = |short: char| {
        command.get_arguments().find(|argument| {
            argument.get_short() == Some(short)
                || argument
                    .get_all_short_aliases()
                    .is_some_and(|aliases| aliases.contains(&short))
        })
    };
    let mut shorts = cluster.chars();
    let first = shorts.next()?;
    let takes_value = find_short(first)?.get_action().takes_values();
    let flags = shorts.as_str();
    let flags = flags.split_once('=').map_or(flags, |(flags, _)| flags);
    // A value may be attached (`-xVALUE`); flags may be clustered (`-hV`).
    (takes_value || flags.chars().all(|short| find_short(short).is_some()))
        .then(|| format!("-{first}"))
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

    const PLAN_ACTIONS: [&str; 4] = [
        "--plan-steps",
        "--plan-run",
        "--ultra-plan",
        "--ultra-plan-run",
    ];

    fn parse_words(words: &[&str]) -> Result<ParsedCli, clap::Error> {
        parse_from([&["commandagent"], words].concat())
    }

    /// Option forms: `--x v`, `--x=v`, flags, and the generated short and long
    /// help and version spellings.
    const KNOWN_FORMS: [&[&str]; 10] = [
        &["--sandbox", "required"],
        &["--sandbox=required"],
        &["--base-url", "http://127.0.0.1:1/v1"],
        &["--offline"],
        &["--yes"],
        &["-h"],
        &["-V"],
        &["-hV"],
        &["--help"],
        &["--version"],
    ];

    #[test]
    fn known_option_position_table_over_actions() {
        let actions: [&[&str]; 8] = [
            &["--plan-steps"],
            &["--plan-run"],
            &["--ultra-plan"],
            &["--ultra-plan-run"],
            &["--doctor"],
            &["--prompt", "hello"],
            &["--think"],
            &[],
        ];
        for action in actions {
            for form in KNOWN_FORMS {
                let refused: [Vec<&str>; 2] = [
                    // after the goal
                    [action, &["build", "app"], form].concat(),
                    // between goal words
                    [action, &["build"], form, &["app"]].concat(),
                ];
                for words in refused {
                    let error = parse_words(&words)
                        .err()
                        .unwrap_or_else(|| panic!("accepted: {words:?}"));
                    assert_eq!(error.kind(), ErrorKind::ArgumentConflict, "{words:?}");
                    assert_eq!(error.exit_code(), 2, "{words:?}");
                    let rendered = error.to_string();
                    assert!(
                        rendered.contains("commandagent [OPTIONS] <GOAL>..."),
                        "{rendered}"
                    );
                    assert!(
                        rendered.contains("commandagent [OPTIONS] -- <GOAL>..."),
                        "{rendered}"
                    );
                }

                // after `--`, whether it precedes or follows the first goal word
                for words in [
                    [action, &["--", "build"], form].concat(),
                    [action, &["build", "--"], form].concat(),
                ] {
                    let parsed =
                        parse_words(&words).unwrap_or_else(|error| panic!("{words:?}: {error}"));
                    let goal = parsed.cli.trailing_goal().unwrap();
                    assert!(goal.ends_with(&form.join(" ")), "{words:?}: {goal}");
                    assert!(!parsed.cli.offline && !parsed.cli.yes, "{words:?}");
                }
            }
        }
    }

    #[test]
    fn known_option_before_the_goal_still_applies() {
        for action in PLAN_ACTIONS {
            for words in [
                ["--offline", "--yes", action, "build", "app"],
                [action, "--offline", "--yes", "build", "app"],
            ] {
                let cli = parse_words(&words).unwrap().cli;
                assert!(cli.offline && cli.yes, "{words:?}");
                assert_eq!(cli.trailing_goal().as_deref(), Some("build app"));
            }
        }
    }

    #[test]
    fn goals_that_only_resemble_options_are_kept() {
        for goal in [
            &["add", "a", "CLI"][..],
            &["Create a CLI that accepts --yes"],
            &["--offline mode for the app"],
            &["support", "--pattern", "and", "-p", "4003"],
            &["support", "--pattern=x", "--helpful", "-Version", "-"],
        ] {
            let words = [&["--plan-run"], goal].concat();
            // A first word with a leading `-` needs `--`.
            let words = if goal[0].starts_with('-') {
                [&["--plan-run", "--"], goal].concat()
            } else {
                words
            };
            let parsed = parse_words(&words).unwrap_or_else(|error| panic!("{words:?}: {error}"));
            assert_eq!(parsed.cli.goal, goal, "{words:?}");
        }
    }

    #[test]
    fn every_defined_option_spelling_is_refused_after_the_goal() {
        let command = parse_command();
        let mut checked = 0;
        for argument in command.get_arguments() {
            let longs = argument
                .get_long()
                .into_iter()
                .chain(argument.get_all_aliases().unwrap_or_default())
                .map(|long| format!("--{long}"));
            let shorts = argument
                .get_short()
                .into_iter()
                .chain(argument.get_all_short_aliases().unwrap_or_default())
                .map(|short| format!("-{short}"));
            for spelling in longs.chain(shorts) {
                let error = parse_words(&["--plan-run", "build", &spelling])
                    .err()
                    .unwrap_or_else(|| panic!("accepted: {spelling}"));
                assert_eq!(error.kind(), ErrorKind::ArgumentConflict, "{spelling}");
                checked += 1;
            }
        }
        // Includes the hidden options and the two added by `command()`.
        assert!(checked > 70, "{checked}");
    }

    #[test]
    fn aliases_and_attached_short_values_are_recognized() {
        let command = clap::Command::new("x")
            .arg(Arg::new("long").long("name").alias("other"))
            .arg(Arg::new("short").short('m').short_alias('n'));
        for (token, expected) in [
            ("--other=secret", Some("--other")),
            ("-msecret", Some("-m")),
            ("-n", Some("-n")),
            ("--nam", None),
            ("-z", None),
        ] {
            assert_eq!(known_option(&command, token).as_deref(), expected);
        }
    }

    #[test]
    fn stray_words_of_other_actions_are_refused() {
        for words in [
            &["--doctor", "foo", "--offline", "--json"][..],
            &["--prompt", "hello", "world", "--offline"],
            &["--think", "high", "--plan-run", "build app"],
            &["add a CLI", "--plan-steps"],
        ] {
            let error = parse_words(words)
                .err()
                .unwrap_or_else(|| panic!("accepted: {words:?}"));
            assert_eq!(error.kind(), ErrorKind::ArgumentConflict, "{words:?}");
        }
    }
}
