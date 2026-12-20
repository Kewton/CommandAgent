use std::collections::BTreeSet;
use std::process::Command;

use commandagent::provider_cli;

const QUICK_START_FLAGS: [&str; 4] = ["--provider", "--model", "--preset", "--no-preset"];
const ONBOARDING_ACTION_FLAGS: [&str; 3] = ["--init", "--doctor", "--prompt"];

fn rendered_help(flag: &str) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_commandagent"))
        .arg(flag)
        .output()
        .expect("run commandagent");
    assert!(
        output.status.success(),
        "commandagent {flag} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn help_sections(help: &str) -> Vec<(String, Vec<String>)> {
    let mut sections: Vec<(String, Vec<String>)> = Vec::new();
    for line in help.lines() {
        if !line.is_empty() && !line.starts_with(char::is_whitespace) && line.ends_with(':') {
            sections.push((line.trim_end_matches(':').to_string(), Vec::new()));
        } else if let Some((_, body)) = sections.last_mut() {
            body.push(line.to_string());
        }
    }
    sections
}

fn rendered_flag_names(text: &str) -> BTreeSet<String> {
    text.lines()
        .filter_map(|line| {
            let indent = line.len() - line.trim_start().len();
            if indent == 0 || indent > 6 {
                return None;
            }
            let trimmed = line.trim_start();
            let rest = if let Some(rest) = trimmed.strip_prefix("--") {
                rest
            } else {
                trimmed.split_once(", --")?.1
            };
            let end = rest
                .find(|character: char| {
                    !(character.is_ascii_lowercase()
                        || character.is_ascii_digit()
                        || character == '-')
                })
                .unwrap_or(rest.len());
            (end > 0).then(|| format!("--{}", &rest[..end]))
        })
        .collect()
}

fn assert_help_sections(help: &str) {
    let sections = help_sections(help);
    let headings = sections
        .iter()
        .map(|(heading, _)| heading.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        headings.first().copied(),
        Some("Actions (use one)"),
        "help must open with the Actions heading, got {headings:?}:\n{help}"
    );
    assert_eq!(
        headings.get(1).copied(),
        Some("Quick Start"),
        "help must show Quick Start right after Actions, got {headings:?}:\n{help}"
    );

    let actions = rendered_flag_names(&sections[0].1.join("\n"));
    for flag in ONBOARDING_ACTION_FLAGS {
        assert!(
            actions.contains(flag),
            "{flag} must stay in the first Actions section: {actions:?}"
        );
    }

    let quick_start = rendered_flag_names(&sections[1].1.join("\n"));
    for flag in QUICK_START_FLAGS {
        assert!(
            quick_start.contains(flag),
            "{flag} must be listed in Quick Start: {quick_start:?}"
        );
        assert!(
            !actions.contains(flag),
            "{flag} must not remain in Actions: {actions:?}"
        );
    }
}

fn public_flag_names() -> BTreeSet<String> {
    provider_cli::command()
        .get_arguments()
        .filter(|argument| !argument.is_hide_set())
        .filter_map(|argument| argument.get_long().map(|long| format!("--{long}")))
        .collect()
}

#[test]
fn long_help_puts_actions_first_and_quick_start_next() {
    assert_help_sections(&rendered_help("--help"));
}

#[test]
fn short_help_puts_actions_first_and_quick_start_next() {
    assert_help_sections(&rendered_help("-h"));
}

#[test]
fn long_help_lists_every_public_flag() {
    let rendered = rendered_flag_names(&rendered_help("--help"));
    for flag in public_flag_names() {
        assert!(
            rendered.contains(&flag),
            "{flag} is missing from --help output: {rendered:?}"
        );
    }
}
