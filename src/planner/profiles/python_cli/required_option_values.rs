//! Derives required option and positional values from a CLI's own `--help`.
//!
//! Required arguments come from the usage line: tokens outside `[...]` are
//! required, `{a,b}` declares the choices, and everything else is resolved by
//! probing the program's own answer (invalid int/float, missing file) rather
//! than from option names or metavar words. A request naming an option is only
//! supporting evidence for which declared option to vary, except the retained
//! legacy entry point that selects a help-listed `--pattern` when requested.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::{display_path, run_cli};

pub(super) const LEGACY_PATTERN_OPTION: &str = "--pattern";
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
    pub(super) required: bool,
    pub(super) aliases: Vec<String>,
    pub(super) legacy_pattern: bool,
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
    pub(super) legacy_order: bool,
}

impl DerivedValues {
    pub(super) fn argv(&self, input_b: bool, value_b: bool) -> Vec<String> {
        let mut argv = Vec::new();
        if self.legacy_order {
            for (index, arg) in self.args.iter().enumerate() {
                if !arg.decl.is_option {
                    self.push_arg(&mut argv, index, arg, input_b, value_b, false);
                }
            }
            for (index, arg) in self.args.iter().enumerate() {
                if arg.decl.is_option && !arg.decl.legacy_pattern {
                    self.push_arg(&mut argv, index, arg, input_b, value_b, true);
                }
            }
            for (index, arg) in self.args.iter().enumerate() {
                if arg.decl.is_option && arg.decl.legacy_pattern {
                    self.push_arg(&mut argv, index, arg, input_b, value_b, true);
                }
            }
            return argv;
        }
        for (index, arg) in self.args.iter().enumerate() {
            self.push_arg(&mut argv, index, arg, input_b, value_b, true);
        }
        argv
    }

    fn push_arg(
        &self,
        argv: &mut Vec<String>,
        index: usize,
        arg: &ResolvedValueArg,
        input_b: bool,
        value_b: bool,
        include_name: bool,
    ) {
        if include_name && arg.decl.is_option {
            argv.push(arg.decl.name.clone());
        }
        if !arg.decl.takes_value {
            return;
        }
        let positional_file = !arg.decl.is_option && arg.kind == Some(ValueKind::File);
        let use_b = if index == self.selected {
            value_b || (input_b && positional_file)
        } else {
            input_b && positional_file
        };
        if use_b {
            argv.push(arg.value_b.clone());
        } else {
            argv.push(arg.value_a.clone());
        }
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

#[derive(Default)]
pub(super) struct CleanupOutcome {
    pub(super) leftover_directories: Vec<String>,
    pub(super) moved_leftover_directories: Vec<(String, String)>,
}

pub(super) struct ProbeWorkspaceCleanup {
    root: PathBuf,
    observed: BTreeMap<String, bool>,
    cleanup_words: BTreeSet<String>,
}

impl ProbeWorkspaceCleanup {
    pub(super) fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            observed: BTreeMap::new(),
            cleanup_words: BTreeSet::new(),
        }
    }

    fn allow_cleanup(&mut self, word: &str) {
        if is_simple_workspace_name(word) {
            self.cleanup_words.insert(word.to_string());
        }
    }

    fn observe_values<'a>(&mut self, values: impl IntoIterator<Item = &'a str>) {
        for value in values {
            if value.is_empty() || self.observed.contains_key(value) {
                continue;
            }
            let exists = std::fs::symlink_metadata(self.root.join(value)).is_ok();
            self.observed.insert(value.to_string(), exists);
        }
    }
    pub(super) fn cleanup_created(&mut self) -> CleanupOutcome {
        let words = std::mem::take(&mut self.cleanup_words);
        let mut outcome = CleanupOutcome::default();
        for word in words {
            if !is_simple_workspace_name(&word) || self.observed.get(&word) != Some(&false) {
                continue;
            }
            let path = self.root.join(&word);
            let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if metadata.is_dir() {
                if std::fs::remove_dir(&path).is_ok() {
                    continue;
                }
                let Ok(rechecked) = std::fs::symlink_metadata(&path) else {
                    continue;
                };
                if !rechecked.is_dir() {
                    continue;
                }
                let evidence_dir = crate::runtime_paths::evidence_dir(&self.root);
                if !ensure_real_directory(&evidence_dir) {
                    outcome.leftover_directories.push(word);
                    continue;
                }
                let leftovers_dir = evidence_dir.join("python-cli-leftovers");
                if !ensure_real_directory(&leftovers_dir) {
                    outcome.leftover_directories.push(word);
                    continue;
                }
                let target = unique_leftover_target(&leftovers_dir, &word);
                if std::fs::rename(&path, &target).is_ok() {
                    let target = display_path(&self.root, &target);
                    outcome.moved_leftover_directories.push((word, target));
                } else {
                    outcome.leftover_directories.push(word);
                }
            } else {
                let _ = std::fs::remove_file(&path);
            }
        }
        outcome.leftover_directories.sort();
        outcome
            .moved_leftover_directories
            .sort_by(|left, right| left.0.cmp(&right.0));
        outcome
    }
}

pub(super) fn ensure_real_directory(path: &Path) -> bool {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata.is_dir(),
        Err(_) => {
            if std::fs::create_dir_all(path).is_err() {
                return false;
            }
            std::fs::symlink_metadata(path)
                .map(|metadata| metadata.is_dir())
                .unwrap_or(false)
        }
    }
}

fn unique_leftover_target(dir: &Path, name: &str) -> PathBuf {
    let mut candidate = dir.join(name);
    let mut suffix = 2usize;
    while std::fs::symlink_metadata(&candidate).is_ok() {
        candidate = dir.join(format!("{name}_{suffix}"));
        suffix += 1;
    }
    candidate
}

impl Drop for ProbeWorkspaceCleanup {
    fn drop(&mut self) {
        let _ = self.cleanup_created();
    }
}

pub(super) struct ParsedHelp {
    pub(super) declarations: Vec<RequiredArgDecl>,
    pub(super) undecided_group: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OptionSpec {
    names: Vec<String>,
    takes_value: bool,
}

pub(super) fn request_names(goal: &str, option: &str) -> bool {
    request_named_options(goal)
        .iter()
        .any(|name| name == option)
}

pub(super) fn parse_required_args(help_text: &str, legacy_pattern: bool) -> Option<ParsedHelp> {
    let specs = parse_option_specs(help_text);
    let Some(usage) = usage_text(help_text) else {
        if !legacy_pattern {
            return None;
        }
        return Some(ParsedHelp {
            declarations: vec![legacy_pattern_declaration(&specs)],
            undecided_group: false,
        });
    };
    let scan = scan_usage_groups(&usage, legacy_pattern);
    let tokens = usage_tokens(&scan.cleaned_usage);
    let positional_names = positional_names(help_text);
    let mut decls = Vec::new();
    let mut index = 1;
    while index < tokens.len() {
        let raw = tokens[index].as_str();
        if raw.is_empty()
            || raw
                .chars()
                .all(|ch| matches!(ch, '|' | '(' | ')' | '[' | ']'))
        {
            index += 1;
            continue;
        }
        let token = raw.to_string();
        if token.starts_with('-') && token.len() > 1 {
            let (name, attached_shape) = split_option_token(&token);
            let spec = spec_for_name(&specs, &name);
            let aliases = spec
                .map(|spec| spec.names.clone())
                .unwrap_or_else(|| vec![name.clone()]);
            let spec_takes = spec.map(|spec| spec.takes_value);
            let next = tokens.get(index + 1);
            let next_available = next.is_some_and(|next| {
                !next.starts_with('-')
                    && !next.starts_with('|')
                    && !next.starts_with('(')
                    && !next.starts_with(')')
            });
            let consume_next = attached_shape.is_none()
                && next_available
                && match spec_takes {
                    Some(true) => true,
                    Some(false) => false,
                    None => !positional_names
                        .iter()
                        .any(|positional| Some(positional) == next),
                };
            let (mut takes_value, mut shape) = if let Some(shape) = attached_shape {
                (true, shape)
            } else if consume_next {
                index += 1;
                (true, parse_shape(next.expect("next token exists")))
            } else if spec_takes == Some(true) {
                (true, ValueShape::Unknown)
            } else {
                (false, ValueShape::Unknown)
            };
            let is_pattern_alias = aliases.iter().any(|alias| alias == LEGACY_PATTERN_OPTION);
            let mut final_name = name;
            let mut legacy_decl = false;
            if legacy_pattern && is_pattern_alias {
                legacy_decl = true;
                final_name = LEGACY_PATTERN_OPTION.to_string();
                takes_value = true;
                shape = ValueShape::Unknown;
            }
            decls.push(RequiredArgDecl {
                name: final_name,
                is_option: true,
                takes_value,
                shape,
                required: true,
                aliases,
                legacy_pattern: legacy_decl,
            });
        } else {
            if legacy_pattern
                && !positional_names
                    .iter()
                    .any(|positional| positional == &token)
            {
                index += 1;
                continue;
            }
            decls.push(RequiredArgDecl {
                name: token.clone(),
                is_option: false,
                takes_value: true,
                shape: parse_shape(&token),
                required: true,
                aliases: Vec::new(),
                legacy_pattern: false,
            });
        }
        index += 1;
    }
    if legacy_pattern && !decls.iter().any(|decl| decl.legacy_pattern) {
        decls.insert(0, legacy_pattern_declaration(&specs));
    }
    Some(ParsedHelp {
        declarations: decls,
        undecided_group: scan.undecided_group,
    })
}

pub(super) fn derive(
    root: &Path,
    entrypoint: &Path,
    declarations: &[RequiredArgDecl],
    goal: &str,
    cleanup: &mut ProbeWorkspaceCleanup,
) -> anyhow::Result<Derivation> {
    for decl in declarations {
        if !decl.legacy_pattern
            && let ValueShape::Choices(choices) = &decl.shape
        {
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
    let legacy_order = declarations.iter().any(|decl| decl.legacy_pattern);
    let selected = declarations
        .iter()
        .position(|decl| decl.legacy_pattern && decl.takes_value)
        .or_else(|| {
            declarations
                .iter()
                .enumerate()
                .filter(|(_, decl)| decl.takes_value)
                .find(|(_, decl)| decl.is_option && decl_matches_named(decl, &named))
                .map(|(index, _)| index)
        })
        .or_else(|| {
            declarations
                .iter()
                .enumerate()
                .find(|(_, decl)| decl.takes_value && decl.is_option)
                .map(|(index, _)| index)
        })
        .or_else(|| {
            declarations
                .iter()
                .enumerate()
                .find(|(_, decl)| decl.takes_value)
                .map(|(index, _)| index)
        })
        .expect("at least one value argument exists");

    let mut reserved = BTreeSet::new();
    for decl in declarations {
        if let ValueShape::Choices(choices) = &decl.shape {
            for choice in choices {
                reserved.insert(choice.clone());
            }
        }
    }
    let text_value_a = choose_free_word(root, TEXT_VALUE_A, &mut reserved);
    let text_value_b = choose_free_word(root, TEXT_VALUE_B, &mut reserved);
    cleanup.allow_cleanup(&text_value_a);
    cleanup.allow_cleanup(&text_value_b);
    let text_input_a = format!("{text_value_a} one\nneutral zulu\n{text_value_b} two\n");
    let text_input_b = format!("{text_value_a} three\nneutral zulu\n{text_value_b} four\n");
    let mut trials = Vec::new();
    for (index, decl) in declarations.iter().enumerate() {
        let kind = if decl.takes_value {
            if decl.legacy_pattern {
                Some(ValueKind::Text)
            } else {
                Some(match &decl.shape {
                    ValueShape::Choices(_) => ValueKind::Choice,
                    ValueShape::Unknown => ValueKind::Text,
                })
            }
        } else {
            None
        };
        let tried = if decl.takes_value {
            if decl.legacy_pattern {
                vec![ValueKind::Text]
            } else {
                match &decl.shape {
                    ValueShape::Choices(_) => vec![ValueKind::Choice],
                    ValueShape::Unknown => vec![ValueKind::Text],
                }
            }
        } else {
            Vec::new()
        };
        let text_candidate = choose_free_word(root, &format!("alpha_probe_{index}"), &mut reserved);
        cleanup.allow_cleanup(&text_candidate);
        trials.push(Trial {
            kind,
            tried,
            text_candidate,
            fixture: None,
        });
    }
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
        cleanup.observe_values(values.iter().map(String::as_str));
        let args = build_argv(declarations, &values, legacy_order);
        let borrowed = args.iter().map(String::as_str).collect::<Vec<_>>();
        let run = run_cli(root, entrypoint, &borrowed, INPUT_A)?;
        let lower = run.stderr.to_ascii_lowercase();
        if (lower.contains("one of the arguments") && lower.contains("is required"))
            || lower.contains("not allowed with argument")
        {
            return Ok(Derivation::NotChecked("argument_set_undecided".to_string()));
        }
        if let Some(index) = refused_argument_index(&lower, declarations) {
            if declarations[index].legacy_pattern {
                converged = true;
                break;
            }
            let passed = &values[index];
            let has_invalid_number =
                lower.contains("invalid int value") || lower.contains("invalid float value");
            let has_file_error = lower.contains("can't open") || lower.contains("no such file");
            if has_invalid_number && !trials[index].tried.contains(&ValueKind::Number) {
                trials[index].kind = Some(ValueKind::Number);
                trials[index].tried.push(ValueKind::Number);
                continue;
            }
            if has_file_error {
                if value_appears_in_message(&lower, passed)
                    && !trials[index].tried.contains(&ValueKind::File)
                {
                    trials[index].kind = Some(ValueKind::File);
                    trials[index].tried.push(ValueKind::File);
                    continue;
                }
                if !value_appears_in_message(&lower, passed) {
                    converged = true;
                    break;
                }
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
        if lower.contains("the following arguments are required") {
            return Ok(Derivation::NotChecked(
                "required_arguments_missing".to_string(),
            ));
        }
        if (lower.contains("can't open") || lower.contains("no such file"))
            && let Some(index) = find_arg_for_error(&lower, declarations, &values)
        {
            if declarations[index].legacy_pattern {
                converged = true;
                break;
            }
            if value_appears_in_message(&lower, &values[index])
                && !trials[index].tried.contains(&ValueKind::File)
            {
                trials[index].kind = Some(ValueKind::File);
                trials[index].tried.push(ValueKind::File);
                continue;
            }
        }
        converged = true;
        break;
    }
    if !converged {
        return Ok(Derivation::NotChecked("kind_unknown".to_string()));
    }

    let selected_kind = trials[selected].kind.unwrap_or(ValueKind::Text);
    let (input_a, input_b) = if selected_kind == ValueKind::Text {
        (text_input_a.clone(), text_input_b.clone())
    } else {
        (NUMBER_INPUT_A.to_string(), NUMBER_INPUT_B.to_string())
    };
    let fixture_content = match selected_kind {
        ValueKind::Number => (NUMBER_INPUT_A, NUMBER_INPUT_B),
        ValueKind::Text => (text_input_a.as_str(), text_input_b.as_str()),
        ValueKind::Choice | ValueKind::File => (INPUT_A, INPUT_B),
    };
    for trial in &trials {
        if let Some((first, second)) = &trial.fixture {
            std::fs::write(root.join(first), fixture_content.0)?;
            std::fs::write(root.join(second), fixture_content.1)?;
        }
    }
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
            Some(ValueKind::Text) => (text_value_a.clone(), text_value_b.clone()),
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
    cleanup.observe_values(
        args.iter()
            .flat_map(|arg| [arg.value_a.as_str(), arg.value_b.as_str()]),
    );
    let value_a = args[selected].value_a.clone();
    let value_b = args[selected].value_b.clone();
    let request_names_selected =
        declarations[selected].is_option && decl_matches_named(&declarations[selected], &named);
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
        legacy_order,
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

fn build_argv(
    declarations: &[RequiredArgDecl],
    values: &[String],
    legacy_order: bool,
) -> Vec<String> {
    let mut args = Vec::new();
    if legacy_order {
        for (index, decl) in declarations.iter().enumerate() {
            if !decl.is_option && decl.takes_value {
                args.push(values[index].clone());
            }
        }
        for (index, decl) in declarations.iter().enumerate() {
            if decl.is_option && !decl.legacy_pattern {
                args.push(decl.name.clone());
                if decl.takes_value {
                    args.push(values[index].clone());
                }
            }
        }
        for (index, decl) in declarations.iter().enumerate() {
            if decl.is_option && decl.legacy_pattern {
                args.push(decl.name.clone());
                if decl.takes_value {
                    args.push(values[index].clone());
                }
            }
        }
        return args;
    }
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

fn decl_matches_named(decl: &RequiredArgDecl, named: &[String]) -> bool {
    named
        .iter()
        .any(|name| decl.name == *name || decl.aliases.iter().any(|alias| alias == name))
}

fn refused_argument_index(lower_stderr: &str, declarations: &[RequiredArgDecl]) -> Option<usize> {
    let marker = "error: argument ";
    let start = lower_stderr.find(marker)? + marker.len();
    let rest = &lower_stderr[start..];
    let label = rest
        .split_once(':')
        .map(|(label, _)| label.trim())
        .unwrap_or(rest);
    let parts = label.split('/').map(str::trim).collect::<Vec<_>>();
    declarations.iter().position(|decl| {
        let name = decl.name.to_ascii_lowercase();
        if parts.iter().any(|part| *part == name) {
            return true;
        }
        decl.aliases.iter().any(|alias| {
            let alias = alias.to_ascii_lowercase();
            parts.iter().any(|part| *part == alias)
        })
    })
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
            && value_appears_in_message(lower_stderr, &candidate)
            && best.is_none_or(|(_, length)| candidate.len() > length)
        {
            best = Some((index, candidate.len()));
        }
    }
    if let Some((index, _)) = best {
        return Some(index);
    }
    for (index, decl) in declarations.iter().enumerate() {
        if !decl.is_option {
            continue;
        }
        let name = decl.name.to_ascii_lowercase();
        let aliases = decl
            .aliases
            .iter()
            .map(|alias| alias.to_ascii_lowercase())
            .collect::<Vec<_>>();
        if lower_stderr.contains(&name) || aliases.iter().any(|alias| lower_stderr.contains(alias))
        {
            return Some(index);
        }
    }
    None
}

fn value_appears_in_message(lower_stderr: &str, value: &str) -> bool {
    let value = value.to_ascii_lowercase();
    if value.is_empty() {
        return false;
    }
    if lower_stderr.contains(&format!("'{value}'"))
        || lower_stderr.contains(&format!("\"{value}\""))
    {
        return true;
    }
    if value.chars().count() == 1 && value.chars().all(|ch| ch.is_ascii_digit()) {
        return false;
    }
    lower_stderr.match_indices(&value).any(|(start, _)| {
        let before = lower_stderr[..start].chars().next_back();
        let after = lower_stderr[start + value.len()..].chars().next();
        value_boundary(before) && value_boundary(after)
    })
}

fn value_boundary(ch: Option<char>) -> bool {
    ch.is_none_or(|c| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')))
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

fn is_simple_workspace_name(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && !value.contains('/')
        && !value.contains('\\')
}

fn workspace_path_exists(root: &Path, name: &str) -> bool {
    std::fs::symlink_metadata(root.join(name)).is_ok()
}

fn choose_free_word(root: &Path, preferred: &str, reserved: &mut BTreeSet<String>) -> String {
    let mut attempt = 1usize;
    loop {
        let candidate = if attempt == 1 {
            preferred.to_string()
        } else {
            format!("{preferred}_{attempt}")
        };
        attempt += 1;
        if reserved.contains(&candidate) || workspace_path_exists(root, &candidate) {
            continue;
        }
        reserved.insert(candidate.clone());
        return candidate;
    }
}

fn legacy_pattern_declaration(specs: &[OptionSpec]) -> RequiredArgDecl {
    let mut aliases = specs
        .iter()
        .find(|spec| spec.names.iter().any(|name| name == LEGACY_PATTERN_OPTION))
        .map(|spec| spec.names.clone())
        .unwrap_or_default();
    if !aliases.iter().any(|name| name == LEGACY_PATTERN_OPTION) {
        aliases.push(LEGACY_PATTERN_OPTION.to_string());
    }
    RequiredArgDecl {
        name: LEGACY_PATTERN_OPTION.to_string(),
        is_option: true,
        takes_value: true,
        shape: ValueShape::Unknown,
        required: false,
        aliases,
        legacy_pattern: true,
    }
}

fn parse_option_specs(help_text: &str) -> Vec<OptionSpec> {
    let mut specs = Vec::new();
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
        let mut names = Vec::new();
        let mut takes_value = false;
        for token in invocation.split_whitespace() {
            let cleaned = token.trim_matches(',');
            if cleaned.is_empty() {
                continue;
            }
            if cleaned.starts_with('-') {
                for part in cleaned.split('/') {
                    let part = part.trim_matches(',');
                    if part.starts_with('-') && part.len() > 1 && !names.iter().any(|n| n == part) {
                        names.push(part.to_string());
                    }
                }
            } else if !cleaned
                .chars()
                .all(|ch| matches!(ch, ',' | '[' | ']' | '.' | '|' | '{' | '}'))
            {
                takes_value = true;
            }
        }
        if !names.is_empty() {
            specs.push(OptionSpec { names, takes_value });
        }
    }
    specs
}

fn spec_for_name<'a>(specs: &'a [OptionSpec], name: &str) -> Option<&'a OptionSpec> {
    specs
        .iter()
        .find(|spec| spec.names.iter().any(|candidate| candidate == name))
}

fn scan_usage_groups(usage: &str, legacy_pattern: bool) -> UsageScan {
    let chars = usage.chars().collect::<Vec<char>>();
    let mut cleaned = String::new();
    let mut undecided_group = false;
    let mut bracket_depth = 0usize;
    let mut index = 0usize;
    while index < chars.len() {
        match chars[index] {
            '[' => {
                bracket_depth += 1;
                cleaned.push('[');
                index += 1;
            }
            ']' => {
                bracket_depth = bracket_depth.saturating_sub(1);
                cleaned.push(']');
                index += 1;
            }
            '(' if bracket_depth == 0 => {
                if index > 0 && !chars[index - 1].is_whitespace() {
                    cleaned.push('(');
                    index += 1;
                    continue;
                }
                let start = index;
                let mut depth = 0usize;
                let mut end = None;
                let mut probe = index;
                while probe < chars.len() {
                    match chars[probe] {
                        '(' => depth += 1,
                        ')' => {
                            depth = depth.saturating_sub(1);
                            if depth == 0 {
                                end = Some(probe);
                                break;
                            }
                        }
                        _ => {}
                    }
                    probe += 1;
                }
                if let Some(end_index) = end {
                    let has_pipe = chars[start + 1..end_index].contains(&'|');
                    if !has_pipe {
                        cleaned.push('(');
                        index += 1;
                        continue;
                    }
                    let length = chars[start..=end_index].len();
                    cleaned.push_str(&" ".repeat(length));
                    if !legacy_pattern {
                        undecided_group = true;
                    }
                    index = end_index + 1;
                } else {
                    cleaned.push(chars[index]);
                    index += 1;
                }
            }
            ch => {
                cleaned.push(ch);
                index += 1;
            }
        }
    }
    UsageScan {
        cleaned_usage: cleaned,
        undecided_group,
    }
}

struct UsageScan {
    cleaned_usage: String,
    undecided_group: bool,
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
