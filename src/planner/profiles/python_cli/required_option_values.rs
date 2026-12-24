//! Derives required option and positional values from a CLI's own `--help`.
//!
//! Required arguments come from the usage line: tokens outside `[...]` are
//! required, `{a,b}` declares the choices, and everything else is resolved by
//! probing the program's own answer (invalid int/float, missing file) rather
//! than from option names or metavar words. A request naming an option is only
//! supporting evidence for which declared option to vary.

use std::path::Path;

use super::{display_path, run_cli};

pub(super) const TEXT_VALUE_A: &str = "alpha";
pub(super) const TEXT_VALUE_B: &str = "bravo";
pub(super) const INPUT_A: &str = "alpha one\nneutral zulu\nbravo two\n";
pub(super) const INPUT_B: &str = "alpha three\nneutral zulu\nbravo four\n";
pub(super) const NUMBER_INPUT_A: &str =
    "1 one\n50 fifty\n2 two\n300 three hundred\n3 three\n40 forty\n200 two hundred\n4 four\n";
pub(super) const NUMBER_INPUT_B: &str =
    "5 five\n60 sixty\n6 six\n400 four hundred\n7 seven\n70 seventy\n500 five hundred\n8 eight\n";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ValueShape {
    Choices(Vec<String>),
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RequiredArgDecl {
    pub(super) name: String,
    pub(super) is_option: bool,
    pub(super) takes_value: bool,
    pub(super) shape: ValueShape,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ValueKind {
    Text,
    Number,
    Choice,
    File,
}

impl ValueKind {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Number => "number",
            Self::Choice => "choice",
            Self::File => "file",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ResolvedValueArg {
    pub(super) decl: RequiredArgDecl,
    pub(super) kind: Option<ValueKind>,
    pub(super) value_a: String,
    pub(super) value_b: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DerivedValues {
    pub(super) args: Vec<ResolvedValueArg>,
    pub(super) selected: usize,
    pub(super) selected_kind: ValueKind,
    pub(super) value_a: String,
    pub(super) value_b: String,
    pub(super) input_a: String,
    pub(super) input_b: String,
    pub(super) positional_fixture_a: Option<String>,
    pub(super) positional_fixture_b: Option<String>,
    pub(super) request_names_selected: bool,
}

impl DerivedValues {
    pub(super) fn argv(&self, input_b: bool, value_b: bool) -> Vec<String> {
        let mut argv = Vec::new();
        for (index, arg) in self.args.iter().enumerate() {
            if arg.decl.is_option {
                argv.push(arg.decl.name.clone());
            }
            if !arg.decl.takes_value {
                continue;
            }
            let value = if index == self.selected {
                if value_b {
                    arg.value_b.clone()
                } else {
                    arg.value_a.clone()
                }
            } else if !arg.decl.is_option && arg.kind == Some(ValueKind::File) && input_b {
                arg.value_b.clone()
            } else {
                arg.value_a.clone()
            };
            argv.push(value);
        }
        argv
    }

    pub(super) fn stdin(&self, input_b: bool) -> &str {
        if input_b {
            &self.input_b
        } else {
            &self.input_a
        }
    }

    pub(super) fn selected_name(&self) -> &str {
        &self.args[self.selected].decl.name
    }

    pub(super) fn selected_is_positional(&self) -> bool {
        !self.args[self.selected].decl.is_option
    }
}

pub(super) enum Derivation {
    Ready(DerivedValues),
    NotChecked(String),
}

pub(super) fn parse_required_args(help_text: &str) -> Option<Vec<RequiredArgDecl>> {
    let usage = usage_text(help_text)?;
    let tokens = usage_tokens(&usage);
    if tokens.is_empty() {
        return None;
    }
    let positional_names = positional_names(help_text);
    let mut decls = Vec::new();
    let mut index = 1;
    while index < tokens.len() {
        let token = &tokens[index];
        if token.starts_with('-') && token.len() > 1 {
            let (name, attached_shape) = split_option_token(token);
            let spec_takes = option_takes_value(help_text, &name);
            let next = tokens.get(index + 1);
            let next_available = next.is_some_and(|next| !next.starts_with('-'));
            let consume_next = attached_shape.is_none()
                && next_available
                && match spec_takes {
                    Some(true) => true,
                    Some(false) => false,
                    None => !positional_names
                        .iter()
                        .any(|positional| Some(positional) == next),
                };
            let (takes_value, shape) = if let Some(shape) = attached_shape {
                (true, shape)
            } else if consume_next {
                index += 1;
                (true, parse_shape(next.expect("next token exists")))
            } else if spec_takes == Some(true) {
                (true, ValueShape::Unknown)
            } else {
                (false, ValueShape::Unknown)
            };
            decls.push(RequiredArgDecl {
                name,
                is_option: true,
                takes_value,
                shape,
            });
        } else {
            decls.push(RequiredArgDecl {
                name: token.clone(),
                is_option: false,
                takes_value: true,
                shape: parse_shape(token),
            });
        }
        index += 1;
    }
    Some(decls)
}

pub(super) fn derive(
    root: &Path,
    entrypoint: &Path,
    declarations: &[RequiredArgDecl],
    goal: &str,
) -> anyhow::Result<Derivation> {
    for decl in declarations {
        if let ValueShape::Choices(choices) = &decl.shape {
            match choices.len() {
                0 => return Ok(Derivation::NotChecked("empty_choices".to_string())),
                1 => return Ok(Derivation::NotChecked("single_choice".to_string())),
                _ => {}
            }
        }
    }

    let named = request_named_options(goal);
    let value_indices = declarations
        .iter()
        .enumerate()
        .filter(|(_, decl)| decl.takes_value)
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    if value_indices.is_empty() {
        return Ok(Derivation::NotChecked("no_value_argument".to_string()));
    }
    let selected = declarations
        .iter()
        .enumerate()
        .filter(|(_, decl)| decl.takes_value)
        .find(|(_, decl)| decl.is_option && named.iter().any(|name| name == &decl.name))
        .or_else(|| {
            declarations
                .iter()
                .enumerate()
                .find(|(_, decl)| decl.takes_value && decl.is_option)
        })
        .or_else(|| {
            declarations
                .iter()
                .enumerate()
                .find(|(_, decl)| decl.takes_value)
        })
        .map(|(index, _)| index)
        .expect("at least one value argument exists");

    let mut trials = declarations
        .iter()
        .enumerate()
        .map(|(index, decl)| Trial {
            kind: if decl.takes_value {
                Some(match &decl.shape {
                    ValueShape::Choices(_) => ValueKind::Choice,
                    ValueShape::Unknown => ValueKind::Text,
                })
            } else {
                None
            },
            tried: if decl.takes_value {
                match &decl.shape {
                    ValueShape::Choices(_) => vec![ValueKind::Choice],
                    ValueShape::Unknown => vec![ValueKind::Text],
                }
            } else {
                Vec::new()
            },
            text_candidate: format!("alpha_probe_{index}"),
            fixture: None,
        })
        .collect::<Vec<_>>();
    let mut legacy_positional_used = false;
    let mut converged = false;
    for _ in 0..16 {
        for &index in &value_indices {
            if trials[index].kind == Some(ValueKind::File) && trials[index].fixture.is_none() {
                let legacy = !declarations[index].is_option && !legacy_positional_used;
                legacy_positional_used |= legacy;
                let pair = write_fixture_pair(root, index, legacy, declarations[index].is_option)?;
                trials[index].fixture = Some(pair);
            }
        }
        let values = declarations
            .iter()
            .enumerate()
            .map(|(index, decl)| trial_value(decl, &trials[index]))
            .collect::<Vec<_>>();
        let args = build_argv(declarations, &values);
        let borrowed = args.iter().map(String::as_str).collect::<Vec<_>>();
        let run = run_cli(root, entrypoint, &borrowed, INPUT_A)?;
        let lower = run.stderr.to_ascii_lowercase();
        let has_invalid_number =
            lower.contains("invalid int value") || lower.contains("invalid float value");
        let has_file_error = lower.contains("can't open") || lower.contains("no such file");
        let argparse_refusal = run.exit_code == Some(2) && lower.contains("error:");
        if !(has_invalid_number || has_file_error || argparse_refusal) {
            converged = true;
            break;
        }
        let Some(index) = find_arg_for_error(&lower, declarations, &values) else {
            return Ok(Derivation::NotChecked("kind_unknown".to_string()));
        };
        if has_invalid_number && !trials[index].tried.contains(&ValueKind::Number) {
            trials[index].kind = Some(ValueKind::Number);
            trials[index].tried.push(ValueKind::Number);
            continue;
        }
        if has_file_error && !trials[index].tried.contains(&ValueKind::File) {
            trials[index].kind = Some(ValueKind::File);
            trials[index].tried.push(ValueKind::File);
            continue;
        }
        if let Some(next) = [ValueKind::Text, ValueKind::Number, ValueKind::File]
            .into_iter()
            .find(|kind| !trials[index].tried.contains(kind))
        {
            trials[index].kind = Some(next);
            trials[index].tried.push(next);
            continue;
        }
        return Ok(Derivation::NotChecked(
            "argparse_refused_text_number_file".to_string(),
        ));
    }
    if !converged {
        return Ok(Derivation::NotChecked("kind_unknown".to_string()));
    }

    let selected_kind = trials[selected].kind.unwrap_or(ValueKind::Text);
    let (input_a, input_b) = if selected_kind == ValueKind::Text {
        (INPUT_A.to_string(), INPUT_B.to_string())
    } else {
        (NUMBER_INPUT_A.to_string(), NUMBER_INPUT_B.to_string())
    };
    let number_b = (NUMBER_INPUT_A
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count()
        / 2)
    .max(2)
    .to_string();
    let mut args = Vec::new();
    let mut positional_fixture_a = None;
    let mut positional_fixture_b = None;
    for (index, decl) in declarations.iter().enumerate() {
        let kind = trials[index].kind;
        let (value_a, value_b) = match kind {
            None => (String::new(), String::new()),
            Some(ValueKind::Choice) => match &decl.shape {
                ValueShape::Choices(choices) => (
                    choices.first().cloned().unwrap_or_default(),
                    choices.last().cloned().unwrap_or_default(),
                ),
                ValueShape::Unknown => (String::new(), String::new()),
            },
            Some(ValueKind::Text) => (TEXT_VALUE_A.to_string(), TEXT_VALUE_B.to_string()),
            Some(ValueKind::Number) => ("1".to_string(), number_b.clone()),
            Some(ValueKind::File) => {
                let pair = trials[index]
                    .fixture
                    .clone()
                    .expect("resolved file argument has fixtures");
                if !decl.is_option && positional_fixture_a.is_none() {
                    positional_fixture_a = Some(pair.0.clone());
                    positional_fixture_b = Some(pair.1.clone());
                }
                pair
            }
        };
        args.push(ResolvedValueArg {
            decl: decl.clone(),
            kind,
            value_a,
            value_b,
        });
    }
    let value_a = args[selected].value_a.clone();
    let value_b = args[selected].value_b.clone();
    let request_names_selected = declarations[selected].is_option
        && named
            .iter()
            .any(|name| name == &declarations[selected].name);
    Ok(Derivation::Ready(DerivedValues {
        args,
        selected,
        selected_kind,
        value_a,
        value_b,
        input_a,
        input_b,
        positional_fixture_a,
        positional_fixture_b,
        request_names_selected,
    }))
}

struct Trial {
    kind: Option<ValueKind>,
    tried: Vec<ValueKind>,
    text_candidate: String,
    fixture: Option<(String, String)>,
}

fn trial_value(decl: &RequiredArgDecl, trial: &Trial) -> String {
    match trial.kind {
        None => String::new(),
        Some(ValueKind::Text) => trial.text_candidate.clone(),
        Some(ValueKind::Number) => "1".to_string(),
        Some(ValueKind::Choice) => match &decl.shape {
            ValueShape::Choices(choices) => choices.first().cloned().unwrap_or_default(),
            ValueShape::Unknown => String::new(),
        },
        Some(ValueKind::File) => trial
            .fixture
            .as_ref()
            .map(|pair| pair.0.clone())
            .unwrap_or_default(),
    }
}

fn build_argv(declarations: &[RequiredArgDecl], values: &[String]) -> Vec<String> {
    let mut args = Vec::new();
    for (index, decl) in declarations.iter().enumerate() {
        if decl.is_option {
            args.push(decl.name.clone());
        }
        if decl.takes_value {
            args.push(values[index].clone());
        }
    }
    args
}

fn find_arg_for_error(
    lower_stderr: &str,
    declarations: &[RequiredArgDecl],
    values: &[String],
) -> Option<usize> {
    let mut best: Option<(usize, usize)> = None;
    for (index, decl) in declarations.iter().enumerate() {
        if !decl.takes_value {
            continue;
        }
        let candidate = values[index].to_ascii_lowercase();
        if !candidate.is_empty()
            && lower_stderr.contains(&candidate)
            && best.is_none_or(|(_, length)| candidate.len() > length)
        {
            best = Some((index, candidate.len()));
        }
    }
    if let Some((index, _)) = best {
        return Some(index);
    }
    for (index, decl) in declarations.iter().enumerate() {
        if decl.is_option && lower_stderr.contains(&decl.name.to_ascii_lowercase()) {
            return Some(index);
        }
    }
    None
}

fn split_option_token(token: &str) -> (String, Option<ValueShape>) {
    match token.split_once('=') {
        Some((name, value)) if !value.is_empty() => (name.to_string(), Some(parse_shape(value))),
        _ => (token.to_string(), None),
    }
}

fn request_named_options(goal: &str) -> Vec<String> {
    let sanitized = goal
        .chars()
        .map(|ch| {
            if matches!(ch, '`' | '"' | '\'') {
                ' '
            } else {
                ch
            }
        })
        .collect::<String>();
    super::help_binding::extract_options(&sanitized)
}

fn write_fixture_pair(
    root: &Path,
    index: usize,
    legacy: bool,
    is_option: bool,
) -> anyhow::Result<(String, String)> {
    let dir = crate::runtime_paths::evidence_dir(root).join("python-cli-fixtures");
    std::fs::create_dir_all(&dir)?;
    let (first_name, second_name) = if legacy {
        (
            "pattern-input-a.txt".to_string(),
            "pattern-input-b.txt".to_string(),
        )
    } else if is_option {
        (
            format!("option-value-{index}-a.txt"),
            format!("option-value-{index}-b.txt"),
        )
    } else {
        (
            format!("positional-value-{index}-a.txt"),
            format!("positional-value-{index}-b.txt"),
        )
    };
    let first = dir.join(first_name);
    let second = dir.join(second_name);
    std::fs::write(&first, INPUT_A)?;
    std::fs::write(&second, INPUT_B)?;
    Ok((display_path(root, &first), display_path(root, &second)))
}

fn parse_shape(token: &str) -> ValueShape {
    let token = token.trim().trim_end_matches("...");
    if token.starts_with('{') && token.ends_with('}') && token.len() >= 2 {
        let inner = &token[1..token.len() - 1];
        let choices = inner
            .split(',')
            .map(|choice| choice.trim().to_string())
            .filter(|choice| !choice.is_empty())
            .collect::<Vec<_>>();
        return ValueShape::Choices(choices);
    }
    ValueShape::Unknown
}

fn option_takes_value(help_text: &str, option: &str) -> Option<bool> {
    let mut in_options = false;
    for raw in help_text.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let indented = raw.starts_with(' ') || raw.starts_with('\t');
        if !indented && trimmed.ends_with(':') {
            let lower = trimmed.to_ascii_lowercase();
            in_options = matches!(lower.as_str(), "options:" | "optional arguments:");
            continue;
        }
        if !in_options {
            continue;
        }
        let content = raw.trim_start();
        if !content.starts_with('-') {
            continue;
        }
        let invocation = content.split("  ").next().unwrap_or(content);
        let tokens = invocation
            .split_whitespace()
            .map(|part| part.trim_end_matches(','))
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>();
        if !tokens.iter().any(|part| *part == option) {
            continue;
        }
        let has_value = tokens.iter().any(|part| !part.starts_with('-'));
        return Some(has_value);
    }
    None
}

fn usage_text(help_text: &str) -> Option<String> {
    let mut in_usage = false;
    let mut out = String::new();
    for line in help_text.lines() {
        let trimmed = line.trim();
        if !in_usage {
            if let Some(rest) = trimmed
                .strip_prefix("usage:")
                .or_else(|| trimmed.strip_prefix("Usage:"))
            {
                in_usage = true;
                out.push_str(rest);
                out.push(' ');
            }
            continue;
        }
        if trimmed.is_empty() {
            break;
        }
        out.push_str(trimmed);
        out.push(' ');
    }
    (in_usage && !out.trim().is_empty()).then_some(out)
}

fn usage_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    for ch in text.chars() {
        match ch {
            '[' => {
                if depth == 0 && !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
                depth += 1;
            }
            ']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    current.clear();
                }
            }
            _ if depth > 0 => {}
            _ if ch.is_whitespace() => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(ch),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn positional_names(help_text: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut in_section = false;
    let mut entry_indent: Option<usize> = None;
    for line in help_text.lines() {
        let trimmed = line.trim();
        if !in_section {
            if trimmed.eq_ignore_ascii_case("positional arguments:") {
                in_section = true;
            }
            continue;
        }
        if trimmed.is_empty() {
            if !names.is_empty() {
                break;
            }
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if indent == 0 && trimmed.ends_with(':') {
            break;
        }
        let expected = *entry_indent.get_or_insert(indent);
        if indent != expected {
            continue;
        }
        if let Some(name) = trimmed.split_whitespace().next() {
            names.push(name.to_string());
        }
    }
    names
}
