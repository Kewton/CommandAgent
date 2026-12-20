use std::collections::BTreeSet;
use std::process::Command;

use commandagent::provider_cli;

const QUICK_START_FLAGS: [&str; 4] = ["--provider", "--model", "--preset", "--no-preset"];
const LEADING_ACTION_FLAGS: [&str; 3] = ["--init", "--doctor", "--prompt"];
const BASIC_FLAGS: [&str; 7] = [
    "--provider",
    "--model",
    "--preset",
    "--no-preset",
    "--init",
    "--doctor",
    "--prompt",
];
const AFTER_HELP: &str = "Run 'commandagent --help' for all options.";
const LONG_HELP_HEADINGS: [&str; 8] = [
    "Quick Start",
    "Actions (use one)",
    "Models and Providers",
    "Planning and Verification",
    "Workspace and State",
    "Display",
    "Goal",
    "Help",
];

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

fn section_headings(sections: &[(String, Vec<String>)]) -> Vec<&str> {
    sections
        .iter()
        .map(|(heading, _)| heading.as_str())
        .collect()
}

fn rendered_flag_names(text: &str) -> Vec<String> {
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

fn public_flag_names() -> BTreeSet<String> {
    provider_cli::command()
        .get_arguments()
        .filter(|argument| !argument.is_hide_set())
        .filter_map(|argument| argument.get_long().map(|long| format!("--{long}")))
        .collect()
}

#[test]
fn long_help_lists_quick_start_first_then_actions() {
    let help = rendered_help("--help");
    let sections = help_sections(&help);
    assert_eq!(section_headings(&sections), &LONG_HELP_HEADINGS[..]);

    let quick_start_names = rendered_flag_names(&sections[0].1.join("\n"));
    let quick_start: Vec<&str> = quick_start_names.iter().map(String::as_str).collect();
    assert_eq!(quick_start, QUICK_START_FLAGS);

    let actions = rendered_flag_names(&sections[1].1.join("\n"));
    assert_eq!(actions.len(), 25, "Actions membership changed: {actions:?}");
    let leading_actions: Vec<&str> = actions[..3].iter().map(String::as_str).collect();
    assert_eq!(leading_actions, LEADING_ACTION_FLAGS);

    let ordered = rendered_flag_names(&help);
    let leading: Vec<&str> = ordered.iter().take(7).map(String::as_str).collect();
    assert_eq!(
        leading, BASIC_FLAGS,
        "--help must start with the seven onboarding flags: {leading:?}"
    );
}

#[test]
fn short_help_lists_only_the_basic_flags_and_the_after_help_note() {
    let help = rendered_help("-h");
    assert!(
        help.trim_end().ends_with(AFTER_HELP),
        "-h must end with the long-help note:\n{help}"
    );
    assert!(help.contains(AFTER_HELP));

    let sections = help_sections(&help);
    assert_eq!(
        section_headings(&sections)
            .into_iter()
            .take(2)
            .collect::<Vec<_>>(),
        vec!["Quick Start", "Actions (use one)"]
    );

    let rendered = rendered_flag_names(&help);
    for flag in BASIC_FLAGS {
        assert!(
            rendered.iter().any(|item| item == flag),
            "{flag} must appear in -h: {rendered:?}"
        );
    }
    for flag in [
        "--pack-verify",
        "--operator-check",
        "--recovery-plan-auto-runs",
    ] {
        assert!(
            !rendered.iter().any(|item| item == flag),
            "{flag} must stay hidden from -h: {rendered:?}"
        );
    }

    let listed: BTreeSet<String> = rendered
        .into_iter()
        .filter(|flag| flag != "--help" && flag != "--version")
        .collect();
    let basic: BTreeSet<String> = BASIC_FLAGS.iter().map(|flag| flag.to_string()).collect();
    assert_eq!(
        listed, basic,
        "-h must list only the basic flags (plus built-in help/version)"
    );
}

#[test]
fn long_help_lists_every_public_flag_and_all_headings_without_the_short_note() {
    let help = rendered_help("--help");
    let rendered: BTreeSet<String> = rendered_flag_names(&help).into_iter().collect();
    let public = public_flag_names();
    assert_eq!(public.len(), 72, "the public flag count must stay 72");

    let listed: BTreeSet<String> = rendered
        .iter()
        .filter(|flag| flag.as_str() != "--help" && flag.as_str() != "--version")
        .cloned()
        .collect();
    assert_eq!(
        listed, public,
        "--help must list every public flag and nothing else"
    );

    let sections = help_sections(&help);
    assert_eq!(section_headings(&sections), LONG_HELP_HEADINGS);

    assert!(
        !help.contains(AFTER_HELP),
        "--help must not include the short-help note:\n{help}"
    );
    assert!(
        !help.contains("Run 'commandagent --help'"),
        "--help must not include the short-help note:\n{help}"
    );
}

fn man_option_blocks(man: &str) -> Vec<(String, String)> {
    let lines: Vec<&str> = man.lines().collect();
    let mut blocks = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        if lines[index] == ".TP" && index + 1 < lines.len() {
            let header = lines[index + 1].to_string();
            let mut body = Vec::new();
            let mut cursor = index + 2;
            while cursor < lines.len() && !lines[cursor].starts_with('.') {
                body.push(lines[cursor]);
                cursor += 1;
            }
            blocks.push((header, body.join(" ").trim().to_string()));
            index = cursor;
        } else {
            index += 1;
        }
    }
    blocks
}

fn roff_escape(text: &str) -> String {
    text.replace('\\', r"\\")
        .replace('-', r"\-")
        .replace('\'', r"\*(Aq")
}

#[test]
fn man_page_describes_every_option() {
    let man = rendered_help("--generate-man");
    let blocks = man_option_blocks(&man);
    assert!(
        !blocks.is_empty(),
        "the man page has no option blocks:\n{man}"
    );

    let undescribed: Vec<&str> = blocks
        .iter()
        .filter(|(_, body)| body.is_empty())
        .map(|(header, _)| header.as_str())
        .collect();
    assert!(
        undescribed.is_empty(),
        "{} man options have no description: {undescribed:?}",
        undescribed.len()
    );
}

#[test]
fn man_page_keeps_detailed_flag_descriptions() {
    const DETAILED_FLAGS: [&str; 6] = [
        "--pack",
        "--offline",
        "--sandbox",
        "--lang",
        "--planner-provider",
        "--base-url",
    ];

    let man = rendered_help("--generate-man");
    let command = provider_cli::command();
    for flag in DETAILED_FLAGS {
        let name = flag.trim_start_matches("--");
        let argument = command
            .get_arguments()
            .find(|argument| argument.get_long() == Some(name))
            .unwrap_or_else(|| panic!("{flag} is not defined"));
        let help = argument
            .get_help()
            .unwrap_or_else(|| panic!("{flag} has no help text"))
            .to_string();
        let description = roff_escape(&help);
        assert!(
            man.contains(&description),
            "{flag} description is missing from the man page: {description}"
        );
    }
}

#[test]
fn man_page_has_no_empty_extra_section_or_short_help_note() {
    let man = rendered_help("--generate-man");
    assert!(man.contains(".TH commandagent 1"), "{man}");
    assert!(
        !man.contains(".SH EXTRA"),
        "the man page must not include an empty EXTRA section:\n{man}"
    );
    assert!(
        !man.contains("Run 'commandagent --help'"),
        "the man page must not include the short-help note:\n{man}"
    );
}
