use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail};
use serde::{Deserialize, Serialize};

use super::launch_form::{self, LaunchForm};
use super::program_location::ProgramLocation;
use crate::bounded_process::{self, BoundedProcessOutcomeKind};
use crate::evidence_envelope::EvidenceFamily;
use crate::minimal_loop::pipeline_probe::{StreamCapture, capture_stream, join_capture};
use crate::minimal_loop::verifier_env;

pub const CASE_BINDING_PATH: &str = "evidence/cli-case-binding.json";
pub const EVIDENCE_PATH: &str = "evidence/cli-probe.json";

/// Evidence lives under `evidence/` for the legacy `cli/main.py` layout and
/// under `.commandagent/evidence/` for src layouts. Readers check both.
pub(crate) fn evidence_dir(root: &Path) -> PathBuf {
    if root.join("cli/main.py").is_file() {
        root.join("evidence")
    } else {
        crate::runtime_paths::evidence_dir(root)
    }
}

pub(crate) fn evidence_relative(root: &Path, name: &str) -> String {
    if root.join("cli/main.py").is_file() {
        format!("evidence/{name}")
    } else {
        format!(".commandagent/evidence/{name}")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Invocation {
    pub(crate) entry: PathBuf,
    pub(crate) launch_form: LaunchForm,
    pub(crate) console_script: Option<String>,
}

impl Invocation {
    pub(crate) fn legacy(entry: impl Into<PathBuf>) -> Self {
        Self {
            entry: entry.into(),
            launch_form: LaunchForm::DirectPath,
            console_script: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReaderLayout {
    #[default]
    LegacyCliMain,
    Resolved,
}
/// A frozen binding must keep the normal/rerun case plus the invalid case. A
/// shorter (for example `cases: []`) file is a binding failure, not a reason to
/// index past the end of the vector.
pub const REQUIRED_BOUND_CASES: usize = 2;
pub(super) const INVALID_OPTION: &str = "--anvil-invalid-probe";

#[derive(Debug, Clone)]
pub struct Config {
    entry: PathBuf,
    usage_paths: Vec<PathBuf>,
    timeout: Duration,
    layout: ReaderLayout,
    location: Option<ProgramLocation>,
    console_scripts: Vec<String>,
    run_key: Option<String>,
    freeze_binding: bool,
    request_text: String,
    prior_check_ran: bool,
    prior_matched_sources: Vec<String>,
}

impl Config {
    pub fn new(entry: impl Into<PathBuf>, usage_paths: &[&str]) -> Self {
        let entry = entry.into();
        Self {
            entry,
            usage_paths: usage_paths.iter().map(PathBuf::from).collect(),
            timeout: Duration::from_secs(5),
            layout: ReaderLayout::LegacyCliMain,
            location: None,
            console_scripts: Vec::new(),
            run_key: None,
            freeze_binding: false,
            request_text: String::new(),
            prior_check_ran: false,
            prior_matched_sources: Vec::new(),
        }
    }

    #[allow(clippy::too_many_arguments, reason = "resolved probe inputs")]
    pub(crate) fn resolved(
        location: ProgramLocation,
        console_scripts: Vec<String>,
        usage_paths: &[String],
        timeout: Duration,
        run_key: Option<String>,
        freeze_binding: bool,
        request_text: String,
    ) -> Self {
        let entry = PathBuf::from(&location.entrypoint);
        Self {
            entry,
            usage_paths: usage_paths.iter().map(PathBuf::from).collect(),
            timeout,
            layout: ReaderLayout::Resolved,
            location: Some(location),
            console_scripts,
            run_key,
            freeze_binding,
            request_text,
            prior_check_ran: false,
            prior_matched_sources: Vec::new(),
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub(crate) fn with_prior_check_ran(mut self, prior_check_ran: bool) -> Self {
        self.prior_check_ran = prior_check_ran;
        self
    }

    pub(crate) fn with_prior_matched_sources(mut self, sources: Vec<String>) -> Self {
        self.prior_matched_sources = sources;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoundCase {
    pub id: String,
    pub args: Vec<String>,
    pub expected_stdout: Vec<String>,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdin: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub comments: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) launch_form: Option<LaunchForm>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub console_script: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unreadable: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseBinding {
    pub entry: String,
    pub cases: Vec<BoundCase>,
    #[serde(default, skip_serializing_if = "is_default_launch_form")]
    pub(crate) launch_form: LaunchForm,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) console_script: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) run_key: Option<String>,
}

fn is_default_launch_form(form: &LaunchForm) -> bool {
    *form == LaunchForm::DirectPath
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Observation {
    pub case_id: String,
    pub args: Vec<String>,
    pub outcome: String,
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
    pub stdout: StreamCapture,
    pub stderr: StreamCapture,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputClaimBinding {
    pub claim: String,
    pub matched: bool,
    pub nearest_miss: Option<String>,
    pub source: Option<String>,
    pub observation: Option<Observation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub capability_id: String,
    pub status: String,
    pub ok: bool,
    pub binding_intact: bool,
    pub c1_ok: bool,
    pub c4_ok: bool,
    pub binding: CaseBinding,
    pub observations: Vec<Observation>,
    pub output_claims: Vec<OutputClaimBinding>,
    pub failure_kinds: Vec<String>,
    #[serde(skip)]
    pub(crate) resolved_unverified_output_lines: Vec<String>,
    #[serde(skip)]
    pub(crate) resolved_unverified_usage_only_lines: Vec<String>,
    #[serde(skip)]
    pub(crate) resolved_heading_lines: Vec<String>,
}

pub fn run(root: &Path, config: Config) -> anyhow::Result<Report> {
    if config.layout == ReaderLayout::Resolved {
        return run_resolved(root, &config);
    }
    run_legacy(root, config)
}

fn run_legacy(root: &Path, config: Config) -> anyhow::Result<Report> {
    validate_config(root, &config)?;
    let candidate = bind_cases(root, &config)?;
    let (binding, binding_intact) = freeze_binding(root, &candidate)?;
    let mut observations = Vec::new();
    if binding_intact {
        observations.push(observe(
            root,
            &config.entry,
            &binding.cases[0].args,
            config.timeout,
            "normal",
        )?);
        observations.push(observe(
            root,
            &config.entry,
            &binding.cases[1].args,
            config.timeout,
            "invalid",
        )?);
        observations.push(observe(
            root,
            &config.entry,
            &binding.cases[0].args,
            config.timeout,
            "normal-rerun",
        )?);
    }
    let c1_ok = observations.len() == 3
        && observations[0].exit_code == Some(0)
        && observations[1].exit_code.is_some_and(|code| code != 0);
    let c4_ok = observations.len() == 3 && equivalent(&observations[0], &observations[2]);
    let output_examples = extract_output_examples(root, &config.usage_paths, &binding.entry)?;
    let mut output_claims = Vec::new();
    for (index, example) in output_examples.into_iter().enumerate() {
        let observation = observe(
            root,
            &config.entry,
            &example.args,
            config.timeout,
            &format!("output-claim-{}", index + 1),
        )?;
        let matched = example
            .expected_stdout
            .iter()
            .all(|claim| observation.stdout.text.lines().any(|line| line == claim));
        output_claims.push(OutputClaimBinding {
            claim: example.expected_stdout.join("\n"),
            matched,
            nearest_miss: (!matched).then(|| observation.stdout.text.clone()),
            source: Some(example.source),
            observation: Some(observation),
        });
    }
    let mut failure_kinds = Vec::new();
    if !binding_intact {
        failure_kinds.push("cli_case_binding_changed".to_string());
    }
    if !c1_ok {
        failure_kinds.push("cli_probe_polarity_violation".to_string());
    }
    if !c4_ok {
        failure_kinds.push("cli_rerun_mismatch".to_string());
    }
    let ok = failure_kinds.is_empty();
    let report = Report {
        capability_id: "cli_probe".to_string(),
        status: if ok { "pass" } else { "failed" }.to_string(),
        ok,
        binding_intact,
        c1_ok,
        c4_ok,
        binding,
        observations,
        output_claims,
        failure_kinds,
        resolved_unverified_output_lines: Vec::new(),
        resolved_unverified_usage_only_lines: Vec::new(),
        resolved_heading_lines: Vec::new(),
    };
    write_json(root, &evidence_relative(root, "cli-probe.json"), &report)?;
    Ok(report)
}

fn validate_config(root: &Path, config: &Config) -> anyhow::Result<()> {
    if config.timeout.is_zero() || config.usage_paths.is_empty() {
        bail!("CLI probe requires a positive timeout and at least one usage path");
    }
    let entry = config.entry.to_string_lossy();
    crate::tools::path_guard::validate_workspace_relative(&entry)?;
    crate::tools::path_guard::resolve_existing(root, &entry)
        .context("CLI entry is not an accessible workspace file")?;
    Ok(())
}

fn bind_cases(root: &Path, config: &Config) -> anyhow::Result<CaseBinding> {
    let entry = config.entry.to_string_lossy().replace('\\', "/");
    let mut normal = None;
    for path in &config.usage_paths {
        if let Some(candidate) = extract_usage_case(root, path, &entry)? {
            normal = Some(candidate);
            break;
        }
    }
    let normal =
        normal.ok_or_else(|| anyhow!("case_extraction_failed: no CLI usage example found"))?;
    Ok(CaseBinding {
        entry,
        cases: vec![
            normal,
            BoundCase {
                id: "invalid".to_string(),
                args: vec![INVALID_OPTION.to_string()],
                expected_stdout: Vec::new(),
                source: "contract:deterministic-invalid-option".to_string(),
                stdin: None,
                comments: Vec::new(),
                launch_form: None,
                console_script: None,
                unreadable: None,
                raw: None,
            },
        ],
        launch_form: LaunchForm::DirectPath,
        console_script: None,
        run_key: None,
    })
}

pub(crate) fn documented_normal_args(root: &Path) -> anyhow::Result<Vec<String>> {
    let config = Config::new("cli/main.py", &["README.md", "USAGE.md"]);
    validate_config(root, &config)?;
    let binding = bind_cases(root, &config)?;
    Ok(binding.cases[0].args.clone())
}

fn extract_usage_case(
    root: &Path,
    relative: &Path,
    entry: &str,
) -> anyhow::Result<Option<BoundCase>> {
    let Some(path) =
        crate::tools::path_guard::resolve_existing(root, &relative.to_string_lossy()).ok()
    else {
        return Ok(None);
    };
    let text = std::fs::read_to_string(path)?;
    let mut fenced = false;
    let mut lines = text.lines().enumerate().peekable();
    while let Some((index, line)) = lines.next() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if !fenced {
            continue;
        }
        let command = line.trim().strip_prefix("$ ").unwrap_or(line.trim());
        let words = command.split_whitespace().collect::<Vec<_>>();
        if words.len() < 2
            || !matches!(words[0], "python" | "python3")
            || words[1].trim_start_matches("./") != entry
        {
            continue;
        }
        let expected_stdout = lines
            .take_while(|(_, next)| !next.trim_start().starts_with("```"))
            .map(|(_, output)| output.trim_end().to_string())
            .filter(|output| !output.is_empty() && !output.starts_with("$ "))
            .collect();
        let args = normalize_usage_args(root, &words[2..]).with_context(|| {
            format!(
                "case_extraction_failed: {}:{}",
                relative.to_string_lossy(),
                index + 1
            )
        })?;
        return Ok(Some(BoundCase {
            id: "normal".to_string(),
            args,
            expected_stdout,
            source: format!("{}:{}", relative.to_string_lossy(), index + 1),
            stdin: None,
            comments: Vec::new(),
            launch_form: None,
            console_script: None,
            unreadable: None,
            raw: None,
        }));
    }
    Ok(None)
}

fn normalize_usage_args(root: &Path, words: &[&str]) -> anyhow::Result<Vec<String>> {
    let mut normalized = Vec::new();
    let mut optional_group = false;
    for word in words {
        let opens = word.matches('[').count();
        let closes = word.matches(']').count();
        if optional_group || opens > 0 {
            if opens > 1 || closes > 1 || (optional_group && opens > 0) {
                bail!("nested or ambiguous optional CLI notation");
            }
            optional_group = closes == 0;
            continue;
        }
        if closes > 0 {
            bail!("unmatched optional CLI notation");
        }
        let argument = normalize_usage_arg(root, word)?;
        if argument.contains(['[', ']', '<', '>']) {
            bail!("unresolved CLI usage notation remains in argv");
        }
        normalized.push(argument);
    }
    if optional_group {
        bail!("unterminated optional CLI notation");
    }
    Ok(normalized)
}

fn normalize_usage_arg(root: &Path, word: &str) -> anyhow::Result<String> {
    if let Some((flag, value)) = word.split_once('=')
        && placeholder_name(value).is_some()
    {
        return Ok(format!(
            "{flag}={}",
            resolve_placeholder(root, placeholder_name(value).unwrap())?
        ));
    }
    if let Some(name) = placeholder_name(word) {
        return resolve_placeholder(root, name);
    }
    if word.contains(['<', '>']) {
        bail!("unsupported embedded CLI placeholder: {word}");
    }
    Ok(word.to_string())
}

fn placeholder_name(word: &str) -> Option<&str> {
    word.strip_prefix('<')?.strip_suffix('>')
}

fn resolve_placeholder(root: &Path, name: &str) -> anyhow::Result<String> {
    let lower = name.trim().to_ascii_lowercase();
    let samples = sample_files(root);
    let sample = sample_for_placeholder(&samples, &lower)
        .ok_or_else(|| anyhow!("no sample artifact binds <{name}>"))?;
    if lower.contains("column") {
        let sample_text = std::fs::read_to_string(root.join(sample))?;
        let header = sample_text
            .lines()
            .next()
            .and_then(|line| {
                line.split(',')
                    .map(str::trim)
                    .find(|value| !value.is_empty())
            })
            .ok_or_else(|| anyhow!("sample CSV has no column binding for <{name}>"))?;
        return Ok(header.to_string());
    }
    if ["pattern", "search", "query", "string"]
        .iter()
        .any(|token| lower.contains(token))
    {
        let sample_text = std::fs::read_to_string(root.join(sample))?;
        let value = sample_text
            .split(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '_' | '-')))
            .find(|value| !value.is_empty())
            .ok_or_else(|| anyhow!("sample text has no value binding for <{name}>"))?;
        return Ok(value.to_string());
    }
    if ["file", "path", "input", "csv", "text", "txt"]
        .iter()
        .any(|token| lower.contains(token))
    {
        return Ok(sample.clone());
    }
    bail!("unsupported CLI placeholder <{name}>")
}

fn sample_files(root: &Path) -> Vec<String> {
    let data = root.join("data");
    let Ok(entries) = std::fs::read_dir(&data) else {
        return Vec::new();
    };
    let mut samples = entries
        .flatten()
        .filter_map(|entry| {
            entry
                .file_type()
                .ok()
                .filter(|kind| kind.is_file())
                .and_then(|_| entry.path().strip_prefix(root).ok().map(Path::to_path_buf))
                .map(|path| path.to_string_lossy().replace('\\', "/"))
        })
        .collect::<Vec<_>>();
    samples.sort();
    samples
}

fn sample_for_placeholder<'a>(samples: &'a [String], name: &str) -> Option<&'a String> {
    let expected_extension = if name.contains("csv") || name.contains("column") {
        Some("csv")
    } else if ["text", "txt", "pattern", "search", "query", "string"]
        .iter()
        .any(|token| name.contains(token))
    {
        Some("txt")
    } else {
        None
    };
    expected_extension
        .and_then(|extension| {
            samples.iter().find(|sample| {
                Path::new(sample).extension().and_then(|ext| ext.to_str()) == Some(extension)
            })
        })
        .or_else(|| samples.first())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OutputExample {
    args: Vec<String>,
    expected_stdout: Vec<String>,
    source: String,
}

fn extract_output_examples(
    root: &Path,
    usage_paths: &[PathBuf],
    entry: &str,
) -> anyhow::Result<Vec<OutputExample>> {
    let mut examples = Vec::new();
    for relative in usage_paths {
        let Some(path) =
            crate::tools::path_guard::resolve_existing(root, &relative.to_string_lossy()).ok()
        else {
            continue;
        };
        let text = std::fs::read_to_string(path)?;
        let lines = text.lines().collect::<Vec<_>>();
        let mut index = 0;
        while index < lines.len() {
            let Some(marker) = fence_marker(lines[index]) else {
                index += 1;
                continue;
            };
            let Some(end) = closing_fence(&lines, index + 1, marker) else {
                break;
            };
            for command_index in index + 1..end {
                let Some(words) = cli_invocation_words(lines[command_index], entry) else {
                    continue;
                };
                let args = normalize_usage_args(root, &words[2..]).with_context(|| {
                    format!(
                        "cli_output_claim_extraction_failed: {}:{}",
                        relative.to_string_lossy(),
                        command_index + 1
                    )
                })?;
                let inline = lines[command_index + 1..end]
                    .iter()
                    .take_while(|line| cli_invocation_words(line, entry).is_none())
                    .map(|line| line.trim_end().to_string())
                    .filter(|line| !line.is_empty() && !line.starts_with("$ "))
                    .collect::<Vec<_>>();
                let (expected_stdout, output_line) = if inline.is_empty() {
                    labeled_output_block(&lines, end + 1)
                        .unwrap_or_else(|| (Vec::new(), command_index + 1))
                } else {
                    (inline, command_index + 2)
                };
                if !expected_stdout.is_empty() {
                    examples.push(OutputExample {
                        args,
                        expected_stdout,
                        source: format!(
                            "{}:{}->{}",
                            relative.to_string_lossy(),
                            command_index + 1,
                            output_line
                        ),
                    });
                }
            }
            index = end + 1;
        }
    }
    Ok(examples)
}

fn cli_invocation_words<'a>(line: &'a str, entry: &str) -> Option<Vec<&'a str>> {
    let command = line.trim().strip_prefix("$ ").unwrap_or(line.trim());
    let words = command.split_whitespace().collect::<Vec<_>>();
    (words.len() >= 2
        && matches!(words[0], "python" | "python3")
        && words[1].trim_start_matches("./") == entry)
        .then_some(words)
}

fn fence_marker(line: &str) -> Option<&'static str> {
    let trimmed = line.trim_start();
    if trimmed.starts_with("```") {
        Some("```")
    } else if trimmed.starts_with("~~~") {
        Some("~~~")
    } else {
        None
    }
}

fn closing_fence(lines: &[&str], start: usize, marker: &str) -> Option<usize> {
    (start..lines.len()).find(|index| lines[*index].trim_start().starts_with(marker))
}

fn labeled_output_block(lines: &[&str], start: usize) -> Option<(Vec<String>, usize)> {
    let mut index = start;
    while index < lines.len() && lines[index].trim().is_empty() {
        index += 1;
    }
    if index >= lines.len()
        || lines[index].trim_start().starts_with('#')
        || !is_output_label(lines[index])
    {
        return None;
    }
    index += 1;
    while index < lines.len() && lines[index].trim().is_empty() {
        index += 1;
    }
    let marker = fence_marker(lines.get(index)?)?;
    let end = closing_fence(lines, index + 1, marker)?;
    let output = lines[index + 1..end]
        .iter()
        .map(|line| line.trim_end().to_string())
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>();
    Some((output, index + 2))
}

fn is_output_label(line: &str) -> bool {
    let normalized = line
        .trim()
        .trim_matches(|ch: char| matches!(ch, '*' | '_' | '`' | ':' | '：'))
        .trim()
        .to_ascii_lowercase();
    matches!(
        normalized.as_str(),
        "output" | "expected output" | "output example" | "出力" | "出力例" | "実行結果"
    )
}

#[derive(Debug, Clone)]
struct ResolvedComment {
    line: usize,
    body: String,
}

#[derive(Debug, Clone)]
struct ResolvedExample {
    line: usize,
    source: String,
    raw: String,
    invocation: Option<Invocation>,
    args: Vec<String>,
    stdin: Option<String>,
    expected: Vec<String>,
    comments: Vec<ResolvedComment>,
    unreadable: Option<String>,
    has_output_example: bool,
    strict_expected: bool,
    labeled_output: bool,
}

#[derive(Debug, Default)]
struct ResolvedReadme {
    examples: Vec<ResolvedExample>,
    headings: Vec<String>,
}

type ResolvedTextBlock<'a> = (Vec<(usize, &'a str)>, bool, bool);

fn resolved_location(source: &str, line: usize) -> String {
    format!("{source}:{line}")
}

fn is_unreadable_invocation_attempt(
    line: &str,
    location: &ProgramLocation,
    console_scripts: &[String],
) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('#')
        || is_output_label(trimmed)
        || trimmed.starts_with('{')
        || trimmed.starts_with('[')
        || trimmed.starts_with('"')
        || is_resolved_command_candidate(trimmed, location, console_scripts)
        || !mentions_resolved_invocation(trimmed, location, console_scripts)
    {
        return false;
    }
    let prompted = ["$ ", "% ", "> "]
        .iter()
        .any(|prefix| trimmed.starts_with(prefix));
    if prompted {
        return true;
    }
    trimmed.split_whitespace().count() >= 2
}

#[derive(Debug, Clone)]
struct RTok {
    text: String,
    quoted: bool,
    op: Option<char>,
}

fn split_resolved_comment(line: &str) -> (String, Option<String>) {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let ch = line[i..].chars().next().unwrap();
        let next = i + ch.len_utf8();
        if let Some(q) = quote {
            if q == '"' && escaped {
                escaped = false;
            } else if q == '"' && ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            i = next;
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '#' if i == 0
                || line[..i]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_whitespace) =>
            {
                let comment = line[next..].trim().to_string();
                return (line[..i].trim_end().to_string(), Some(comment));
            }
            _ => {}
        }
        i = next;
    }
    (line.to_string(), None)
}

fn lex_resolved_line(line: &str) -> Result<Vec<RTok>, String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quoted_any = false;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut chars = line.chars().peekable();
    let flush = |cur: &mut String, quoted_any: &mut bool, tokens: &mut Vec<RTok>| {
        if !cur.is_empty() || *quoted_any {
            tokens.push(RTok {
                text: std::mem::take(cur),
                quoted: *quoted_any,
                op: None,
            });
        }
        *quoted_any = false;
    };
    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if q == '"' && escaped {
                cur.push(ch);
                escaped = false;
                continue;
            }
            if q == '"' && ch == '\\' {
                match chars.peek().copied() {
                    Some('"') | Some('\\') => {
                        cur.push(chars.next().unwrap());
                    }
                    Some('$') | Some('`') => return Err("shell expansion".to_string()),
                    Some(other) => {
                        cur.push('\\');
                        cur.push(other);
                        chars.next();
                    }
                    None => cur.push('\\'),
                }
                continue;
            }
            if ch == q {
                quote = None;
                continue;
            }
            if q == '"' && matches!(ch, '$' | '`') {
                return Err("shell expansion".to_string());
            }
            cur.push(ch);
            continue;
        }
        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                quoted_any = true;
            }
            '\\' => {
                if let Some(next) = chars.next() {
                    cur.push(next);
                } else {
                    return Err("dangling escape".to_string());
                }
            }
            c if c.is_whitespace() => flush(&mut cur, &mut quoted_any, &mut tokens),
            '|' | '<' | '>' | ';' | '&' => {
                if ch == '|' && chars.peek() == Some(&'|') {
                    return Err("shell operator".to_string());
                }
                if ch == '&' && chars.peek() == Some(&'&') {
                    return Err("shell operator".to_string());
                }
                if matches!(ch, '>' | ';' | '&') {
                    return Err(format!("shell operator {ch}"));
                }
                flush(&mut cur, &mut quoted_any, &mut tokens);
                tokens.push(RTok {
                    text: ch.to_string(),
                    quoted: false,
                    op: Some(ch),
                });
            }
            '`' | '$' | '*' | '?' => return Err("shell expansion/glob".to_string()),
            _ => cur.push(ch),
        }
    }
    if quote.is_some() {
        return Err("unterminated quote".to_string());
    }
    flush(&mut cur, &mut quoted_any, &mut tokens);
    Ok(tokens)
}

fn decode_cli_escapes(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        let Some(next) = chars.next() else {
            out.push('\\');
            break;
        };
        match next {
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => out.push('\r'),
            '\\' => out.push('\\'),
            '0' => out.push('\0'),
            'x' => {
                let mut hex = String::new();
                for _ in 0..2 {
                    if let Some(c) = chars.peek().copied()
                        && c.is_ascii_hexdigit()
                    {
                        hex.push(c);
                        chars.next();
                    }
                }
                if hex.len() == 2
                    && let Ok(value) = u8::from_str_radix(&hex, 16)
                {
                    out.push(value as char);
                    continue;
                }
                out.push_str("\\x");
                out.push_str(&hex);
            }
            other => out.push(other),
        }
    }
    out
}

fn resolved_pipe_stdin(root: &Path, words: &[String]) -> Result<String, String> {
    let Some(first) = words.first() else {
        return Err("empty pipe source".to_string());
    };
    if first == "cat" {
        let files = &words[1..];
        if files.is_empty() {
            return Err("cat without file".to_string());
        }
        let mut out = String::new();
        for file in files {
            let path = Path::new(file);
            if path.is_absolute() || file.split('/').any(|part| part == "..") {
                return Err("pipe file outside workspace".to_string());
            }
            let resolved = crate::tools::path_guard::resolve_existing(root, file)
                .map_err(|_| format!("pipe file missing: {file}"))?;
            out.push_str(
                &std::fs::read_to_string(resolved)
                    .map_err(|_| format!("pipe file unreadable: {file}"))?,
            );
        }
        return Ok(out);
    }
    if first == "printf" {
        let Some(format) = words.get(1) else {
            return Err("printf without format".to_string());
        };
        let mut args = words[2..].iter();
        let mut out = String::new();
        let mut chars = format.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch != '%' {
                out.push(ch);
                continue;
            }
            match chars.peek().copied() {
                Some('%') => {
                    chars.next();
                    out.push('%');
                }
                Some('s') => {
                    chars.next();
                    out.push_str(args.next().map(String::as_str).unwrap_or(""));
                }
                Some(_) | None => return Err("unsupported printf format".to_string()),
            }
        }
        return Ok(decode_cli_escapes(&out));
    }
    if first == "echo" {
        let mut newline = true;
        let mut escapes = false;
        let mut index = 1;
        while let Some(flag) = words.get(index) {
            if !matches!(flag.as_str(), "-n" | "-e" | "-ne" | "-en") {
                break;
            }
            if flag.contains('n') {
                newline = false;
            }
            if flag.contains('e') {
                escapes = true;
            }
            index += 1;
        }
        let mut text = words[index..].join(" ");
        if escapes {
            text = decode_cli_escapes(&text);
        }
        if newline {
            text.push('\n');
        }
        return Ok(text);
    }
    Err("unsupported pipe source".to_string())
}

fn resolved_placeholder_value(root: &Path, name: &str) -> Option<String> {
    let data = root.join("data");
    let mut samples = std::fs::read_dir(data)
        .ok()?
        .flatten()
        .filter(|entry| entry.path().is_file())
        .filter_map(|entry| {
            entry
                .path()
                .strip_prefix(root)
                .ok()
                .map(|path| path.to_string_lossy().replace('\\', "/"))
        })
        .collect::<Vec<_>>();
    samples.sort();
    if samples.is_empty() {
        return None;
    }
    let lower = name.to_ascii_lowercase();
    if lower.contains("column") || lower.contains("csv") {
        let sample = samples
            .iter()
            .find(|sample| sample.ends_with(".csv"))
            .unwrap_or(&samples[0]);
        let text = std::fs::read_to_string(root.join(sample)).ok()?;
        let header = text.lines().next()?;
        return header
            .split(',')
            .map(str::trim)
            .find(|value| !value.is_empty())
            .map(str::to_string);
    }
    if ["pattern", "search", "query", "string"]
        .iter()
        .any(|token| lower.contains(token))
    {
        let sample = samples
            .iter()
            .find(|sample| sample.ends_with(".txt"))
            .unwrap_or(&samples[0]);
        let text = std::fs::read_to_string(root.join(sample)).ok()?;
        let value = text
            .split(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '_' | '-')))
            .find(|value| !value.is_empty())?;
        return Some(value.to_string());
    }
    Some(samples[0].clone())
}

fn normalize_resolved_args(root: &Path, tokens: &[RTok]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut optional = false;
    for token in tokens {
        if token.quoted {
            out.push(token.text.clone());
            continue;
        }
        let word = token.text.as_str();
        let opens = word.matches('[').count();
        let closes = word.matches(']').count();
        if optional || opens > 0 {
            if opens > 1 || closes > 1 || (optional && opens > 0) {
                return Err("ambiguous optional notation".to_string());
            }
            optional = closes == 0;
            continue;
        }
        if closes > 0 {
            return Err("unmatched optional notation".to_string());
        }
        if word.starts_with('<') && word.ends_with('>') && word.len() > 2 {
            let value = resolved_placeholder_value(root, &word[1..word.len() - 1])
                .ok_or_else(|| format!("unresolved placeholder {word}"))?;
            out.push(value);
            continue;
        }
        if word.contains(['<', '>', '[', ']']) {
            return Err(format!("unsupported notation {word}"));
        }
        out.push(word.to_string());
    }
    if optional {
        return Err("unterminated optional group".to_string());
    }
    Ok(out)
}

fn mentions_resolved_invocation(
    line: &str,
    location: &ProgramLocation,
    console_scripts: &[String],
) -> bool {
    let clean = split_resolved_comment(line).0;
    let entry = location.entrypoint.trim_start_matches("./");
    let module = launch_form::module_of(&location.entrypoint);
    let package = location.package.as_str();
    clean.split_whitespace().any(|word| {
        let word = word.trim_matches(['\'', '"']).trim_start_matches("./");
        word == entry
            || word == module
            || word == package
            || console_scripts.iter().any(|script| script == word)
    })
}

fn looks_like_command_word(line: &str, console_scripts: &[String]) -> bool {
    let trimmed = line.trim();
    let trimmed = trimmed.strip_prefix("$ ").unwrap_or(trimmed).trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return false;
    }
    let clean = split_resolved_comment(trimmed).0;
    let mut words = clean.split_whitespace();
    let first = words.next().unwrap_or_default();
    if first.contains('=') && first.contains("PYTHONPATH") {
        return true;
    }
    matches!(
        first,
        "python" | "python3" | "printf" | "echo" | "cat" | "pip"
    ) || console_scripts.iter().any(|script| script == first)
        || clean.contains('|')
        || clean.contains('<')
}

fn is_resolved_command_candidate(
    line: &str,
    location: &ProgramLocation,
    console_scripts: &[String],
) -> bool {
    mentions_resolved_invocation(line, location, console_scripts)
        && looks_like_command_word(line, console_scripts)
}

fn parse_resolved_command(
    root: &Path,
    location: &ProgramLocation,
    console_scripts: &[String],
    source_label: &str,
    line_no: usize,
    raw_line: &str,
) -> Result<(ResolvedExample, Option<String>), String> {
    let trimmed = raw_line.trim();
    let code = trimmed.strip_prefix("$ ").unwrap_or(trimmed).trim();
    let (code, inline_comment) = split_resolved_comment(code);
    let tokens = lex_resolved_line(&code)?;
    let mut pipe_at = None;
    let mut redir_at = None;
    for (index, token) in tokens.iter().enumerate() {
        if token.op == Some('|') {
            if pipe_at.is_some() {
                return Err("unsupported pipeline".to_string());
            }
            pipe_at = Some(index);
        } else if token.op == Some('<') {
            if redir_at.is_some() {
                return Err("multiple redirections".to_string());
            }
            redir_at = Some(index);
        }
    }
    if pipe_at.is_some() && redir_at.is_some() {
        return Err("unsupported pipeline with redirection".to_string());
    }
    let mut stdin_text = None;
    let mut command_tokens = tokens.clone();
    if let Some(index) = redir_at {
        if index + 1 >= command_tokens.len() {
            return Err("redirection missing file".to_string());
        }
        let file = command_tokens[index + 1].text.clone();
        command_tokens.drain(index..index + 2);
        let path = Path::new(&file);
        if path.is_absolute() || file.split('/').any(|part| part == "..") {
            return Err("redirection outside workspace".to_string());
        }
        let resolved = crate::tools::path_guard::resolve_existing(root, &file)
            .map_err(|_| format!("redirection file missing: {file}"))?;
        stdin_text = Some(
            std::fs::read_to_string(resolved)
                .map_err(|_| format!("redirection file unreadable: {file}"))?,
        );
    }
    if let Some(index) = pipe_at {
        let left = tokens[..index]
            .iter()
            .map(|token| token.text.clone())
            .collect::<Vec<_>>();
        stdin_text = Some(resolved_pipe_stdin(root, &left)?);
        command_tokens = tokens[index + 1..].to_vec();
    }
    if command_tokens.iter().any(|token| token.op.is_some()) {
        return Err("unsupported shell control operator".to_string());
    }
    let mut index = 0usize;
    let mut env_prefix = false;
    while index < command_tokens.len() {
        let text = &command_tokens[index].text;
        let quoted = command_tokens[index].quoted;
        if quoted || !text.contains('=') {
            break;
        }
        let Some((name, value)) = text.split_once('=') else {
            break;
        };
        if !name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            break;
        }
        if name != "PYTHONPATH" || !matches!(value, "src" | "./src") {
            return Err(format!("unsupported env {name}"));
        }
        env_prefix = true;
        index += 1;
    }
    let command_start = index;
    let classify_line = command_tokens[command_start..]
        .iter()
        .map(|token| token.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let mut form = launch_form::classify_line(&classify_line, location, console_scripts)
        .ok_or_else(|| "unsupported CLI invocation form".to_string())?;
    if env_prefix {
        form = match form {
            LaunchForm::DirectPath => LaunchForm::EnvDirectPath,
            LaunchForm::Module => LaunchForm::EnvModule,
            other => other,
        };
    }
    let mut console_script = None;
    let mut index = command_start;
    if form == LaunchForm::ConsoleScript {
        let script = command_tokens
            .get(index)
            .map(|token| token.text.clone())
            .ok_or_else(|| "console script missing".to_string())?;
        if !console_scripts.iter().any(|name| name == &script) {
            return Err("unknown console script".to_string());
        }
        console_script = Some(script);
        index += 1;
    } else if matches!(form, LaunchForm::Module | LaunchForm::EnvModule) {
        index += 1;
        while index < command_tokens.len() && command_tokens[index].text.starts_with('-') {
            let flag = command_tokens[index].text.clone();
            index += 1;
            if flag == "-m" {
                break;
            }
            if flag.starts_with("-c") {
                return Err("python -c".to_string());
            }
        }
        if index >= command_tokens.len() {
            return Err("module missing".to_string());
        }
        index += 1;
    } else {
        index += 1;
        while index < command_tokens.len() && command_tokens[index].text.starts_with('-') {
            let flag = command_tokens[index].text.clone();
            if flag.starts_with("-c") {
                return Err("python -c".to_string());
            }
            if !matches!(flag.as_str(), "-B" | "-u" | "-O") {
                return Err(format!("unsupported python flag {flag}"));
            }
            index += 1;
        }
        if index >= command_tokens.len() {
            return Err("program path missing".to_string());
        }
        let target = command_tokens[index]
            .text
            .trim_matches(['\'', '"'])
            .trim_start_matches("./")
            .replace('\\', "/");
        if target != location.entrypoint {
            return Err("other file".to_string());
        }
        index += 1;
    }
    let args = normalize_resolved_args(root, &command_tokens[index..])?;
    let invocation = Invocation {
        entry: PathBuf::from(&location.entrypoint),
        launch_form: form,
        console_script,
    };
    let example = ResolvedExample {
        line: line_no,
        source: source_label.to_string(),
        raw: raw_line.trim().to_string(),
        invocation: Some(invocation),
        args,
        stdin: stdin_text,
        expected: Vec::new(),
        comments: Vec::new(),
        unreadable: None,
        has_output_example: false,
        strict_expected: true,
        labeled_output: false,
    };
    Ok((example, inline_comment))
}

fn logical_resolved_lines(body: &[(usize, &str)]) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut index = 0usize;
    while index < body.len() {
        let line_no = body[index].0;
        let mut merged = body[index].1.to_string();
        while !merged.trim_start().starts_with('#') && merged.trim_end().ends_with('\\') {
            let trimmed = merged.trim_end();
            merged = trimmed[..trimmed.len() - 1].to_string();
            index += 1;
            if index >= body.len() {
                break;
            }
            merged.push_str(body[index].1);
        }
        out.push((line_no, merged));
        index += 1;
    }
    out
}

fn parse_resolved_text(
    root: &Path,
    location: &ProgramLocation,
    console_scripts: &[String],
    text: &str,
    source_label: &str,
) -> ResolvedReadme {
    let raw = text.lines().collect::<Vec<_>>();
    let mut out = ResolvedReadme::default();
    let mut blocks: Vec<ResolvedTextBlock<'_>> = Vec::new();
    let mut index = 0usize;
    let mut label_pending = false;
    while index < raw.len() {
        let trimmed = raw[index].trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            let marker = if trimmed.starts_with("```") { '`' } else { '~' };
            let run = trimmed.chars().take_while(|ch| *ch == marker).count();
            let mut end = index + 1;
            while end < raw.len() {
                let candidate = raw[end].trim();
                if candidate.starts_with(marker)
                    && candidate.chars().take_while(|ch| *ch == marker).count() >= run
                    && candidate.chars().all(|ch| ch == marker)
                {
                    break;
                }
                end += 1;
            }
            let closed = end < raw.len();
            let content_end = if closed { end } else { raw.len() };
            let body = raw[index + 1..content_end]
                .iter()
                .enumerate()
                .map(|(offset, line)| (index + 2 + offset, *line))
                .collect::<Vec<_>>();
            blocks.push((body, true, label_pending));
            label_pending = false;
            index = if closed { end + 1 } else { raw.len() };
            continue;
        }
        if trimmed.is_empty() {
            index += 1;
            continue;
        }
        if is_output_label(trimmed) {
            label_pending = true;
            index += 1;
            continue;
        }
        if trimmed.starts_with("$ ") {
            let mut body = vec![(index + 1, raw[index])];
            let mut next = index + 1;
            while next < raw.len() {
                let candidate = raw[next].trim();
                if candidate.is_empty()
                    || candidate.starts_with("```")
                    || candidate.starts_with("~~~")
                    || candidate.starts_with("$ ")
                    || is_output_label(candidate)
                {
                    break;
                }
                body.push((next + 1, raw[next]));
                next += 1;
            }
            blocks.push((body, false, label_pending));
            label_pending = false;
            index = next;
            continue;
        }
        label_pending = false;
        index += 1;
    }
    let mut pending: Option<usize> = None;
    let mut pending_labeled = false;
    for (body, fenced, labeled_before) in blocks {
        let logical = logical_resolved_lines(&body);
        let contains_readable_command = logical
            .iter()
            .any(|(_, line)| is_resolved_command_candidate(line.trim(), location, console_scripts));
        let contains_dollar_command = logical
            .iter()
            .any(|(_, line)| line.trim().starts_with("$ "));
        let contains_other_command = logical.iter().any(|(_, line)| {
            let trimmed = line.trim();
            looks_like_command_word(trimmed, console_scripts)
                && !mentions_resolved_invocation(trimmed, location, console_scripts)
        });
        let contains_unreadable_attempt = logical
            .iter()
            .any(|(_, line)| is_unreadable_invocation_attempt(line, location, console_scripts));
        if let Some(pending_index) = pending {
            let pending_ready = out
                .examples
                .get(pending_index)
                .is_some_and(|example| example.expected.is_empty() && example.comments.is_empty());
            let can_attach_output = pending_ready
                && !contains_readable_command
                && !contains_dollar_command
                && (labeled_before || (!contains_other_command && !contains_unreadable_attempt));
            if can_attach_output {
                let mut attached = false;
                let mut saw_label = false;
                let mut output_lines = Vec::new();
                for (_, line) in &logical {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if is_output_label(trimmed) {
                        saw_label = true;
                        continue;
                    }
                    output_lines.push(line.trim_end().to_string());
                    attached = true;
                }
                if attached {
                    if let Some(example) = out.examples.get_mut(pending_index) {
                        example.expected.extend(output_lines);
                        example.has_output_example = true;
                        let strict = labeled_before || saw_label || pending_labeled;
                        example.strict_expected = strict;
                        if strict {
                            example.labeled_output = true;
                        }
                    }
                    pending = None;
                    pending_labeled = false;
                    continue;
                }
            }
        }
        let mut current: Option<usize> = None;
        let mut last_was_blank = true;
        let mut block_label_seen = false;
        for (line_no, line) in &logical {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                last_was_blank = true;
                continue;
            }
            if trimmed.starts_with('#') {
                if let Some(current_index) = current {
                    let next_non_empty = logical
                        .iter()
                        .skip_while(|(number, _)| *number <= *line_no)
                        .find(|(_, next)| !next.trim().is_empty());
                    let next_is_immediate_command =
                        next_non_empty.is_some_and(|(next_no, next)| {
                            *next_no == *line_no + 1
                                && is_resolved_command_candidate(
                                    next.trim(),
                                    location,
                                    console_scripts,
                                )
                        });
                    if last_was_blank && fenced && next_is_immediate_command {
                        out.headings.push(resolved_location(source_label, *line_no));
                    } else {
                        let body_text = trimmed
                            .strip_prefix("# ")
                            .unwrap_or_else(|| trimmed.strip_prefix('#').unwrap_or(trimmed))
                            .trim()
                            .to_string();
                        if let Some(example) = out.examples.get_mut(current_index) {
                            example.comments.push(ResolvedComment {
                                line: *line_no,
                                body: body_text,
                            });
                            if example.unreadable.is_some() {
                                example.has_output_example = true;
                            }
                        }
                    }
                }
                last_was_blank = false;
                continue;
            }
            if is_output_label(trimmed) {
                if let Some(current_index) = current {
                    block_label_seen = true;
                    if let Some(example) = out.examples.get_mut(current_index) {
                        example.labeled_output = true;
                        example.strict_expected = true;
                    }
                }
                last_was_blank = false;
                continue;
            }
            let dollar_command = trimmed.starts_with("$ ");
            if dollar_command || is_resolved_command_candidate(trimmed, location, console_scripts) {
                if dollar_command
                    && !mentions_resolved_invocation(trimmed, location, console_scripts)
                {
                    current = None;
                    last_was_blank = false;
                    continue;
                }
                if is_resolved_command_candidate(trimmed, location, console_scripts) {
                    let parsed = parse_resolved_command(
                        root,
                        location,
                        console_scripts,
                        source_label,
                        *line_no,
                        line,
                    );
                    match parsed {
                        Ok((mut example, inline_comment)) => {
                            if let Some(comment) = inline_comment {
                                example.comments.push(ResolvedComment {
                                    line: *line_no,
                                    body: comment,
                                });
                            }
                            if block_label_seen {
                                example.labeled_output = true;
                                example.strict_expected = true;
                            }
                            out.examples.push(example);
                            current = Some(out.examples.len() - 1);
                        }
                        Err(reason) => {
                            let mut example = ResolvedExample {
                                line: *line_no,
                                source: source_label.to_string(),
                                raw: line.trim().to_string(),
                                invocation: None,
                                args: Vec::new(),
                                stdin: None,
                                expected: Vec::new(),
                                comments: Vec::new(),
                                unreadable: Some(reason),
                                has_output_example: false,
                                strict_expected: true,
                                labeled_output: false,
                            };
                            let (_, inline_comment) = split_resolved_comment(
                                line.trim().strip_prefix("$ ").unwrap_or(line.trim()).trim(),
                            );
                            if let Some(comment) = inline_comment {
                                example.comments.push(ResolvedComment {
                                    line: *line_no,
                                    body: comment,
                                });
                                example.has_output_example = true;
                            }
                            out.examples.push(example);
                            current = Some(out.examples.len() - 1);
                        }
                    }
                    last_was_blank = false;
                    continue;
                }
                if mentions_resolved_invocation(trimmed, location, console_scripts) {
                    let mut example = ResolvedExample {
                        line: *line_no,
                        source: source_label.to_string(),
                        raw: line.trim().to_string(),
                        invocation: None,
                        args: Vec::new(),
                        stdin: None,
                        expected: Vec::new(),
                        comments: Vec::new(),
                        unreadable: Some("unsupported invocation form".to_string()),
                        has_output_example: false,
                        strict_expected: true,
                        labeled_output: false,
                    };
                    let (_, inline_comment) = split_resolved_comment(
                        line.trim().strip_prefix("$ ").unwrap_or(line.trim()).trim(),
                    );
                    if let Some(comment) = inline_comment {
                        example.comments.push(ResolvedComment {
                            line: *line_no,
                            body: comment,
                        });
                        example.has_output_example = true;
                    }
                    out.examples.push(example);
                    current = Some(out.examples.len() - 1);
                }
                last_was_blank = false;
                continue;
            }
            let inside_labeled_or_unreadable = block_label_seen
                || current
                    .and_then(|index| out.examples.get(index))
                    .is_some_and(|example| example.labeled_output || example.unreadable.is_some());
            if !inside_labeled_or_unreadable
                && mentions_resolved_invocation(trimmed, location, console_scripts)
                && is_unreadable_invocation_attempt(trimmed, location, console_scripts)
            {
                let mut example = ResolvedExample {
                    line: *line_no,
                    source: source_label.to_string(),
                    raw: line.trim().to_string(),
                    invocation: None,
                    args: Vec::new(),
                    stdin: None,
                    expected: Vec::new(),
                    comments: Vec::new(),
                    unreadable: Some("unreadable invocation form".to_string()),
                    has_output_example: false,
                    strict_expected: true,
                    labeled_output: false,
                };
                let (_, inline_comment) = split_resolved_comment(trimmed);
                if let Some(comment) = inline_comment {
                    example.comments.push(ResolvedComment {
                        line: *line_no,
                        body: comment,
                    });
                    example.has_output_example = true;
                }
                out.examples.push(example);
                current = Some(out.examples.len() - 1);
                last_was_blank = false;
                continue;
            }
            if let Some(current_index) = current
                && let Some(example) = out.examples.get_mut(current_index)
            {
                example.expected.push(line.trim_end().to_string());
                example.has_output_example = true;
                if block_label_seen || example.labeled_output {
                    example.strict_expected = true;
                }
            }
            last_was_blank = false;
        }
        if let Some(current_index) = current
            && let Some(example) = out.examples.get(current_index)
            && example.expected.is_empty()
            && example.comments.is_empty()
            && !example.has_output_example
        {
            pending = Some(current_index);
            pending_labeled = block_label_seen || example.labeled_output;
        } else {
            pending = None;
            pending_labeled = false;
        }
    }
    out
}

fn parse_resolved_readme(
    root: &Path,
    config: &Config,
    location: &ProgramLocation,
) -> ResolvedReadme {
    let mut out = ResolvedReadme::default();
    for usage_path in &config.usage_paths {
        let relative = usage_path.to_string_lossy().replace('\\', "/");
        let Some(path) = crate::tools::path_guard::resolve_existing(root, &relative).ok() else {
            continue;
        };
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        let parsed = parse_resolved_text(root, location, &config.console_scripts, &text, &relative);
        out.examples.extend(parsed.examples);
        out.headings.extend(parsed.headings);
    }
    out
}

fn invocation_matches(
    invocation: &Invocation,
    entry: &str,
    launch_form: LaunchForm,
    console_script: Option<&str>,
) -> bool {
    invocation.entry.to_string_lossy().replace('\\', "/") == entry
        && invocation.launch_form == launch_form
        && invocation.console_script.as_deref() == console_script
}

fn bound_case_from_example(id: String, example: &ResolvedExample) -> BoundCase {
    let (launch_form, console_script) = example
        .invocation
        .as_ref()
        .map(|invocation| {
            (
                Some(invocation.launch_form),
                invocation.console_script.clone(),
            )
        })
        .unwrap_or((None, None));
    BoundCase {
        id,
        args: example.args.clone(),
        expected_stdout: example.expected.clone(),
        source: resolved_location(&example.source, example.line),
        stdin: example.stdin.clone(),
        comments: example
            .comments
            .iter()
            .map(|comment| comment.body.clone())
            .collect(),
        launch_form,
        console_script,
        unreadable: example.unreadable.clone(),
        raw: Some(example.raw.clone()),
    }
}

fn invalid_bound_case() -> BoundCase {
    BoundCase {
        id: "invalid".to_string(),
        args: vec![INVALID_OPTION.to_string()],
        expected_stdout: Vec::new(),
        source: "contract:deterministic-invalid-option".to_string(),
        stdin: None,
        comments: Vec::new(),
        launch_form: None,
        console_script: None,
        unreadable: None,
        raw: None,
    }
}

fn frozen_case_matches(
    frozen: &BoundCase,
    example: &ResolvedExample,
    binding: &CaseBinding,
) -> bool {
    if resolved_location(&example.source, example.line) != frozen.source {
        return false;
    }
    if let Some(raw) = &frozen.raw
        && example.raw != *raw
    {
        return false;
    }
    if example.args != frozen.args
        || example.stdin != frozen.stdin
        || example.unreadable != frozen.unreadable
    {
        return false;
    }
    if !frozen
        .expected_stdout
        .iter()
        .all(|line| example.expected.iter().any(|current| current == line))
    {
        return false;
    }
    if !frozen
        .comments
        .iter()
        .all(|body| example.comments.iter().any(|comment| comment.body == *body))
    {
        return false;
    }
    match example.invocation.as_ref() {
        Some(invocation) => {
            if frozen.id == "normal"
                && !invocation_matches(
                    invocation,
                    &binding.entry,
                    binding.launch_form,
                    binding.console_script.as_deref(),
                )
            {
                return false;
            }
            if let Some(form) = frozen.launch_form
                && invocation.launch_form != form
            {
                return false;
            }
            if frozen.launch_form.is_some() && invocation.console_script != frozen.console_script {
                return false;
            }
            true
        }
        None => frozen.launch_form.is_none(),
    }
}

fn frozen_binding_present(readme: &ResolvedReadme, frozen: &CaseBinding) -> bool {
    if frozen.cases.len() < REQUIRED_BOUND_CASES
        || !frozen.cases.iter().any(|case| case.id == "invalid")
    {
        return false;
    }
    frozen
        .cases
        .iter()
        .filter(|case| case.id != "invalid")
        .all(|frozen_case| {
            readme
                .examples
                .iter()
                .any(|example| frozen_case_matches(frozen_case, example, frozen))
        })
}

fn freeze_resolved_binding(
    root: &Path,
    candidate: &CaseBinding,
    readme: &ResolvedReadme,
    run_key: Option<&str>,
    prior_check_ran: bool,
) -> anyhow::Result<(CaseBinding, bool, bool)> {
    let Some(current_key) = run_key.filter(|key| !key.is_empty()) else {
        return Ok((candidate.clone(), false, false));
    };
    let path = evidence_dir(root).join("cli-case-binding.json");
    let relative = evidence_relative(root, "cli-case-binding.json");
    if path.exists()
        && let Ok(bytes) = std::fs::read(&path)
        && let Ok(frozen) = serde_json::from_slice::<CaseBinding>(&bytes)
        && frozen.run_key.as_deref() == Some(current_key)
    {
        return Ok((
            frozen.clone(),
            frozen_binding_present(readme, &frozen),
            true,
        ));
    }
    if prior_check_ran {
        return Ok((candidate.clone(), false, true));
    }
    let mut stored = candidate.clone();
    stored.run_key = Some(current_key.to_string());
    write_json(root, &relative, &stored)?;
    Ok((stored, true, false))
}

fn run_resolved(root: &Path, config: &Config) -> anyhow::Result<Report> {
    validate_config(root, config)?;
    let location = config
        .location
        .as_ref()
        .context("resolved CLI probe is missing its program location")?;
    let mut readme = parse_resolved_readme(root, config, location);
    let request = parse_resolved_text(
        root,
        location,
        &config.console_scripts,
        &config.request_text,
        "request",
    );
    readme.examples.extend(request.examples);
    readme.headings.extend(request.headings);
    let entry = location.entrypoint.clone();
    let readable_indices = readme
        .examples
        .iter()
        .enumerate()
        .filter(|(_, example)| example.unreadable.is_none() && example.invocation.is_some())
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    let normal_index = readable_indices.first().copied();
    let mut unverified_output_lines = Vec::new();
    let mut unverified_usage_only_lines = Vec::new();
    for example in &readme.examples {
        if example.unreadable.is_none() {
            continue;
        }
        if example.has_output_example || !example.comments.is_empty() {
            unverified_output_lines.push(resolved_location(&example.source, example.line));
            unverified_output_lines.extend(
                example
                    .comments
                    .iter()
                    .map(|comment| resolved_location(&example.source, comment.line)),
            );
        } else {
            unverified_usage_only_lines.push(resolved_location(&example.source, example.line));
        }
    }
    unverified_output_lines.sort_unstable();
    unverified_output_lines.dedup();
    unverified_usage_only_lines.sort_unstable();
    unverified_usage_only_lines.dedup();
    if config.freeze_binding && config.run_key.as_deref().is_none_or(str::is_empty) {
        let binding = CaseBinding {
            entry,
            cases: Vec::new(),
            launch_form: LaunchForm::DirectPath,
            console_script: None,
            run_key: None,
        };
        let failure_kinds = vec![
            "cli_case_binding:run_key_missing".to_string(),
            "required_check_not_run:C1".to_string(),
            "required_check_not_run:C2".to_string(),
            "required_check_not_run:C3".to_string(),
            "required_check_not_run:C4".to_string(),
        ];
        let report = Report {
            capability_id: "cli_probe".to_string(),
            status: "failed".to_string(),
            ok: false,
            binding_intact: false,
            c1_ok: false,
            c4_ok: false,
            binding,
            observations: Vec::new(),
            output_claims: Vec::new(),
            failure_kinds,
            resolved_unverified_output_lines: unverified_output_lines,
            resolved_unverified_usage_only_lines: unverified_usage_only_lines,
            resolved_heading_lines: readme.headings.clone(),
        };
        write_json(root, &evidence_relative(root, "cli-probe.json"), &report)?;
        return Ok(report);
    }
    let normal_invocation =
        normal_index.and_then(|index| readme.examples[index].invocation.clone());
    let mut cases = Vec::new();
    if let Some(index) = normal_index {
        cases.push(bound_case_from_example(
            "normal".to_string(),
            &readme.examples[index],
        ));
    }
    cases.push(invalid_bound_case());
    for (index, example) in readme.examples.iter().enumerate() {
        if Some(index) == normal_index {
            continue;
        }
        cases.push(bound_case_from_example(
            format!("example-{}", index + 1),
            example,
        ));
    }
    let candidate = CaseBinding {
        entry: entry.clone(),
        cases,
        launch_form: normal_invocation
            .as_ref()
            .map(|invocation| invocation.launch_form)
            .unwrap_or_default(),
        console_script: normal_invocation
            .as_ref()
            .and_then(|invocation| invocation.console_script.clone()),
        run_key: if config.freeze_binding {
            config.run_key.clone()
        } else {
            None
        },
    };
    let (binding, binding_intact, _had_prior) = if config.freeze_binding {
        freeze_resolved_binding(
            root,
            &candidate,
            &readme,
            config.run_key.as_deref(),
            config.prior_check_ran,
        )?
    } else {
        (candidate, true, false)
    };
    let Some(normal_index) = normal_index else {
        let mut failure_kinds = vec![
            "cli_case_binding:cases_missing".to_string(),
            "required_check_not_run:C1".to_string(),
            "required_check_not_run:C2".to_string(),
            "required_check_not_run:C3".to_string(),
            "required_check_not_run:C4".to_string(),
        ];
        if !binding_intact {
            failure_kinds.push("cli_case_binding_changed".to_string());
        }
        let report = Report {
            capability_id: "cli_probe".to_string(),
            status: "failed".to_string(),
            ok: false,
            binding_intact,
            c1_ok: false,
            c4_ok: false,
            binding,
            observations: Vec::new(),
            output_claims: Vec::new(),
            failure_kinds,
            resolved_unverified_output_lines: unverified_output_lines,
            resolved_unverified_usage_only_lines: unverified_usage_only_lines,
            resolved_heading_lines: readme.headings.clone(),
        };
        write_json(root, &evidence_relative(root, "cli-probe.json"), &report)?;
        return Ok(report);
    };
    let binding_invocation = Invocation {
        entry: PathBuf::from(&binding.entry),
        launch_form: binding.launch_form,
        console_script: binding.console_script.clone(),
    };
    let normal_case = binding.cases.iter().find(|case| case.id == "normal");
    let invalid_case = binding.cases.iter().find(|case| case.id == "invalid");
    let normal_args = normal_case
        .map(|case| case.args.clone())
        .unwrap_or_default();
    let normal_stdin = normal_case.and_then(|case| case.stdin.clone()).or_else(|| {
        readme
            .examples
            .iter()
            .find(|example| example.unreadable.is_none() && example.args == normal_args)
            .and_then(|example| example.stdin.clone())
    });
    let mut observations = Vec::new();
    if binding_intact
        && binding.cases.len() >= REQUIRED_BOUND_CASES
        && let (Some(normal_case), Some(invalid_case)) = (normal_case, invalid_case)
    {
        observations.push(observe_invocation(
            root,
            &binding_invocation,
            &normal_case.args,
            normal_stdin.as_deref(),
            config.timeout,
            "normal",
        )?);
        observations.push(observe_invocation(
            root,
            &binding_invocation,
            &invalid_case.args,
            normal_stdin.as_deref(),
            config.timeout,
            "invalid",
        )?);
        observations.push(observe_invocation(
            root,
            &binding_invocation,
            &normal_case.args,
            normal_stdin.as_deref(),
            config.timeout,
            "normal-rerun",
        )?);
    }
    let c1_ok = observations.len() == 3
        && observations[0].exit_code == Some(0)
        && observations[1].exit_code.is_some_and(|code| code != 0);
    let c4_ok = observations.len() == 3 && equivalent(&observations[0], &observations[2]);
    let mut output_claims = Vec::new();
    for (index, example) in readme.examples.iter().enumerate() {
        if example.unreadable.is_some() {
            continue;
        }
        let Some(invocation) = example.invocation.as_ref() else {
            continue;
        };
        let observation = if index == normal_index && !observations.is_empty() {
            observations[0].clone()
        } else {
            observe_invocation(
                root,
                invocation,
                &example.args,
                example.stdin.as_deref(),
                config.timeout,
                &format!("output-claim-{}", index + 1),
            )?
        };
        let stdout_lines = observation
            .stdout
            .text
            .lines()
            .map(|line| line.trim_end().to_string())
            .collect::<Vec<_>>();
        let mut expected = example.expected.clone();
        for comment in &example.comments {
            if observation.exit_code == Some(0)
                && stdout_lines.iter().any(|line| line == &comment.body)
            {
                expected.push(comment.body.clone());
            } else {
                unverified_output_lines.push(resolved_location(&example.source, comment.line));
            }
        }
        if expected.is_empty() {
            continue;
        }
        let exit_ok = observation.exit_code == Some(0);
        let matched = exit_ok
            && expected
                .iter()
                .all(|claim| stdout_lines.iter().any(|line| line == claim));
        let location = resolved_location(&example.source, example.line);
        if !matched && !example.strict_expected {
            if config
                .prior_matched_sources
                .iter()
                .any(|source| source == &location)
            {
                // An unlabeled example that matched earlier in this run no
                // longer matches: keep it as a failed claim, not unverified.
                output_claims.push(OutputClaimBinding {
                    claim: expected.join("\n"),
                    matched: false,
                    nearest_miss: Some(observation.stdout.text.clone()),
                    source: Some(location),
                    observation: Some(observation),
                });
            } else {
                unverified_output_lines.push(location);
            }
            continue;
        }
        output_claims.push(OutputClaimBinding {
            claim: expected.join("\n"),
            matched,
            nearest_miss: (!matched).then(|| observation.stdout.text.clone()),
            source: Some(resolved_location(&example.source, example.line)),
            observation: Some(observation),
        });
    }
    unverified_output_lines.sort_unstable();
    unverified_output_lines.dedup();
    unverified_usage_only_lines.sort_unstable();
    unverified_usage_only_lines.dedup();
    let mut failure_kinds = Vec::new();
    if !binding_intact {
        failure_kinds.push("cli_case_binding_changed".to_string());
    }
    if observations.is_empty() {
        if !binding_intact {
            failure_kinds.push("required_check_not_run:C1".to_string());
            failure_kinds.push("required_check_not_run:C4".to_string());
        }
    } else {
        if !c1_ok {
            failure_kinds.push("cli_probe_polarity_violation".to_string());
        }
        if !c4_ok {
            failure_kinds.push("cli_rerun_mismatch".to_string());
        }
    }
    let claims_failed = output_claims.iter().any(|claim| !claim.matched);
    let ok = failure_kinds.is_empty() && !claims_failed && unverified_output_lines.is_empty();
    let status = if ok { "pass" } else { "failed" };
    let report = Report {
        capability_id: "cli_probe".to_string(),
        status: status.to_string(),
        ok,
        binding_intact,
        c1_ok,
        c4_ok,
        binding,
        observations,
        output_claims,
        failure_kinds,
        resolved_unverified_output_lines: unverified_output_lines,
        resolved_unverified_usage_only_lines: unverified_usage_only_lines,
        resolved_heading_lines: readme.headings.clone(),
    };
    write_json(root, &evidence_relative(root, "cli-probe.json"), &report)?;
    Ok(report)
}

fn freeze_binding(root: &Path, candidate: &CaseBinding) -> anyhow::Result<(CaseBinding, bool)> {
    let path = root.join(CASE_BINDING_PATH);
    if path.exists() {
        let frozen = serde_json::from_slice::<CaseBinding>(&std::fs::read(path)?)?;
        // A frozen binding with too few cases cannot satisfy the normal/rerun/invalid
        // observations the probe indexes. Record it as a binding failure instead of
        // panicking on `cases[0]`/`cases[1]` later.
        let intact = frozen.cases.len() >= REQUIRED_BOUND_CASES && frozen == *candidate;
        return Ok((frozen, intact));
    }
    write_json(root, CASE_BINDING_PATH, candidate)?;
    Ok((candidate.clone(), true))
}

pub(super) fn observe(
    root: &Path,
    entry: &Path,
    args: &[String],
    timeout: Duration,
    case_id: &str,
) -> anyhow::Result<Observation> {
    observe_invocation(
        root,
        &Invocation::legacy(entry.to_path_buf()),
        args,
        None,
        timeout,
        case_id,
    )
}

fn module_for_entry(entry: &Path) -> String {
    let text = entry.to_string_lossy().replace('\\', "/");
    if let Some(package) = text
        .strip_prefix("src/")
        .and_then(|tail| tail.strip_suffix("/__main__.py"))
    {
        return package.replace('/', ".");
    }
    launch_form::module_of(&text)
}

fn console_shim(root: &Path, name: &str) -> anyhow::Result<String> {
    let (module, function) = launch_form::console_script_entry(root, name)
        .with_context(|| format!("console script `{name}` has no module:function target"))?;
    let dir = evidence_dir(root).join("console-scripts");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(name);
    let src = root.join("src");
    let body = format!(
        "import importlib, sys\npath = {}\nif path not in sys.path: sys.path.insert(0, path)\nmod = importlib.import_module({})\nfn = getattr(mod, {})\nsys.exit(fn())\n",
        serde_json::to_string(&src.to_string_lossy())?,
        serde_json::to_string(&module)?,
        serde_json::to_string(&function)?,
    );
    std::fs::write(&path, body)?;
    Ok(path.to_string_lossy().to_string())
}

pub(super) fn observe_invocation(
    root: &Path,
    invocation: &Invocation,
    args: &[String],
    stdin_text: Option<&str>,
    timeout: Duration,
    case_id: &str,
) -> anyhow::Result<Observation> {
    let mut command = match invocation.launch_form {
        LaunchForm::DirectPath => {
            let mut command = verifier_env::normalized_command_at_root("python3", root);
            command.arg("-B").arg(&invocation.entry).args(args);
            command
        }
        LaunchForm::EnvDirectPath => {
            // bounded_process applies a fixed child environment allowlist that
            // does not pass PYTHONPATH through, so insert the src root inside
            // the interpreter without invoking a shell.
            const SCRIPT: &str = "import runpy,sys\nsrc, entry = sys.argv[1], sys.argv[2]\nsys.path.insert(0, src)\nsys.argv = [entry] + sys.argv[3:]\nrunpy.run_path(entry, run_name='__main__')\n";
            let mut command = verifier_env::normalized_command_at_root("python3", root);
            command
                .arg("-B")
                .arg("-c")
                .arg(SCRIPT)
                .arg(root.join("src"))
                .arg(invocation.entry.to_string_lossy().as_ref())
                .args(args);
            command
        }
        LaunchForm::Module | LaunchForm::EnvModule => {
            const SCRIPT: &str = "import runpy,sys\nsrc, module = sys.argv[1], sys.argv[2]\nsys.path.insert(0, src)\nsys.argv = [module] + sys.argv[3:]\nrunpy.run_module(module, run_name='__main__', alter_sys=True)\n";
            let module = module_for_entry(&invocation.entry);
            let mut command = verifier_env::normalized_command_at_root("python3", root);
            command
                .arg("-B")
                .arg("-c")
                .arg(SCRIPT)
                .arg(root.join("src"))
                .arg(module)
                .args(args);
            command
        }
        LaunchForm::ConsoleScript => {
            let name = invocation
                .console_script
                .as_deref()
                .context("console script invocation is missing its name")?;
            let shim = console_shim(root, name)?;
            let mut command = verifier_env::normalized_command_at_root("python3", root);
            command
                .env("PYTHONPATH", root.join("src"))
                .arg("-B")
                .arg(shim)
                .args(args);
            command
        }
    };
    command
        .current_dir(root)
        .stdin(if stdin_text.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let started = Instant::now();
    let mut child = bounded_process::spawn_child(&mut command)?;
    let stdout = capture_stream(
        child.stdout.take().context("CLI stdout pipe missing")?,
        24_000,
    );
    let stderr = capture_stream(
        child.stderr.take().context("CLI stderr pipe missing")?,
        24_000,
    );
    let stdin_writer = stdin_text.map(|text| {
        let text = text.to_string();
        let stdin = child.stdin.take();
        std::thread::spawn(move || {
            if let Some(mut stdin) = stdin {
                let _ = stdin.write_all(text.as_bytes());
                let _ = stdin.flush();
            }
        })
    });
    let remaining = timeout.saturating_sub(started.elapsed());
    let outcome = bounded_process::wait_with_timeout(child, remaining)?;
    if let Some(handle) = stdin_writer {
        let _ = handle.join();
    }
    Ok(Observation {
        case_id: case_id.to_string(),
        args: args.to_vec(),
        outcome: match outcome.kind {
            BoundedProcessOutcomeKind::Exited => "exited",
            _ => "timed_out",
        }
        .to_string(),
        exit_code: outcome.status.and_then(|status| status.code()),
        duration_ms: outcome.elapsed.as_millis().try_into().unwrap_or(u64::MAX),
        stdout: join_capture(stdout, "stdout")?,
        stderr: join_capture(stderr, "stderr")?,
    })
}

fn equivalent(first: &Observation, second: &Observation) -> bool {
    crate::minimal_loop::rerun_consistency::reproduced(
        &(
            &first.outcome,
            first.exit_code,
            &first.stdout,
            &first.stderr,
        ),
        &(
            &second.outcome,
            second.exit_code,
            &second.stdout,
            &second.stderr,
        ),
    )
}

pub(super) fn write_json<T: Serialize>(
    root: &Path,
    relative: &str,
    value: &T,
) -> anyhow::Result<()> {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().context("CLI evidence parent missing")?)?;
    crate::evidence_envelope::write_json_for_path(&path, value, EvidenceFamily::C, relative, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MEASURED_FIXTURE: &str = "tests/corpus/apps/test0725_cli_elev_003/fixtures";
    // Test-only upper bound. It only waits for child completion; a fast child
    // returns immediately, so load no longer turns a pass into a timeout.
    const TEST_TIMEOUT: Duration = Duration::from_secs(30);

    /// Probe a fixture under the test-only child bound and require that every
    /// observation ended because the child exited on its own, never because the
    /// bound fired. The product default timeout is left untouched.
    fn run_expecting_exit(root: &Path, config: Config) -> Report {
        let report = run(root, config.with_timeout(TEST_TIMEOUT)).unwrap();
        let exited = report
            .observations
            .iter()
            .chain(
                report
                    .output_claims
                    .iter()
                    .filter_map(|claim| claim.observation.as_ref()),
            )
            .all(|observation| observation.outcome == "exited");
        assert!(
            exited,
            "an observation did not terminate on its own: {report:?}"
        );
        report
    }

    fn fixture(script: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("cli")).unwrap();
        std::fs::write(dir.path().join("cli/main.py"), script).unwrap();
        std::fs::write(
            dir.path().join("README.md"),
            "## Usage\n\n```console\n$ python3 cli/main.py sample.csv\nvalue=7\n```\n",
        )
        .unwrap();
        dir
    }

    fn measured_fixture(include_sample: bool) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for relative in ["README.md", "cli/main.py"] {
            let target = dir.path().join(relative);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            crate::exec_fixture::stage(
                &target,
                Some(&std::fs::read_to_string(Path::new(MEASURED_FIXTURE).join(relative)).unwrap()),
                "644",
            );
        }
        if include_sample {
            let target = dir.path().join("data/sample.txt");
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            crate::exec_fixture::stage(
                &target,
                Some(
                    &std::fs::read_to_string(Path::new(MEASURED_FIXTURE).join("data/sample.txt"))
                        .unwrap(),
                ),
                "644",
            );
        }
        dir
    }

    #[test]
    fn probe_observes_both_exit_polarities_and_rerun_equality() {
        let dir = fixture(
            "import sys\nif '--anvil-invalid-probe' in sys.argv: raise SystemExit(2)\nprint('value=7')\n",
        );
        let report = run_expecting_exit(
            dir.path(),
            Config::new("cli/main.py", &["README.md", "USAGE.md"]),
        );
        assert!(report.ok, "{report:?}");
        assert_eq!(report.observations[0].exit_code, Some(0));
        assert_eq!(report.observations[1].exit_code, Some(2));
        assert!(report.c4_ok);
        assert!(dir.path().join(CASE_BINDING_PATH).is_file());
    }

    #[test]
    fn swallowing_cli_is_rejected_when_invalid_input_exits_zero() {
        let dir = fixture("print('value=7')\n");
        let report = run_expecting_exit(dir.path(), Config::new("cli/main.py", &["README.md"]));
        assert!(!report.ok);
        assert!(!report.c1_ok);
        assert!(
            report
                .failure_kinds
                .contains(&"cli_probe_polarity_violation".to_string())
        );
    }

    #[test]
    fn first_bound_usage_case_is_frozen_before_execution() {
        let dir = fixture(
            "import sys\nif '--anvil-invalid-probe' in sys.argv: raise SystemExit(2)\nprint('value=7')\n",
        );
        let config = || Config::new("cli/main.py", &["README.md"]);
        assert!(run_expecting_exit(dir.path(), config()).ok);
        let frozen = std::fs::read(dir.path().join(CASE_BINDING_PATH)).unwrap();
        std::fs::write(
            dir.path().join("README.md"),
            "```console\n$ python3 cli/main.py replacement.csv\nvalue=8\n```\n",
        )
        .unwrap();

        let report = run_expecting_exit(dir.path(), config());

        assert!(!report.binding_intact);
        assert!(report.observations.is_empty());
        assert_eq!(
            std::fs::read(dir.path().join(CASE_BINDING_PATH)).unwrap(),
            frozen
        );
        assert_eq!(report.binding.cases[0].args, ["sample.csv"]);
    }

    #[test]
    fn measured_optional_and_placeholder_usage_normalizes_to_sample_values() {
        let dir = measured_fixture(true);

        let report = run_expecting_exit(dir.path(), Config::new("cli/main.py", &["README.md"]));

        assert_eq!(
            report.binding.cases[0].args,
            ["data/sample.txt", "--pattern", "Apple"]
        );
        assert_eq!(report.binding.cases[0].source, "README.md:8");
        assert!(
            report.binding.cases[0]
                .args
                .iter()
                .all(|arg| !arg.contains(['[', ']', '<', '>']))
        );
        assert_eq!(report.observations[0].exit_code, Some(0));
    }

    #[test]
    fn measured_usage_without_sample_binding_fails_honestly() {
        let dir = measured_fixture(false);

        let error = run(dir.path(), Config::new("cli/main.py", &["README.md"])).unwrap_err();

        assert!(
            error.to_string().contains("case_extraction_failed"),
            "{error:#}"
        );
        assert!(!dir.path().join(CASE_BINDING_PATH).exists());
    }

    #[test]
    fn empty_frozen_case_binding_fails_instead_of_panicking() {
        let dir = fixture(
            "import sys\nif '--anvil-invalid-probe' in sys.argv: raise SystemExit(2)\nprint('value=7')\n",
        );
        let binding_path = dir.path().join(CASE_BINDING_PATH);
        std::fs::create_dir_all(binding_path.parent().unwrap()).unwrap();
        let frozen = r#"{"entry":"cli/main.py","cases":[]}"#;
        std::fs::write(&binding_path, frozen).unwrap();

        let report = run(dir.path(), Config::new("cli/main.py", &["README.md"])).unwrap();

        assert!(!report.binding_intact, "{report:?}");
        assert!(report.observations.is_empty(), "{report:?}");
        assert!(report.binding.cases.is_empty(), "{report:?}");
        assert!(
            report
                .failure_kinds
                .contains(&"cli_case_binding_changed".to_string()),
            "{report:?}"
        );
        assert_eq!(std::fs::read_to_string(&binding_path).unwrap(), frozen);
    }

    #[test]
    fn measured_readme_extracts_two_output_examples_and_rejects_both() {
        let dir = measured_fixture(true);

        let report = run_expecting_exit(dir.path(), Config::new("cli/main.py", &["README.md"]));

        assert!(report.c1_ok);
        assert!(report.c4_ok);
        assert_eq!(report.output_claims.len(), 2);
        assert!(
            report.output_claims.iter().all(|claim| !claim.matched),
            "{:?}",
            report.output_claims
        );
        assert_eq!(
            report.output_claims[0].claim,
            "I like apple.\nApple is red.\nAn apple a day keeps the doctor away."
        );
        assert_eq!(
            report.output_claims[0].nearest_miss.as_deref(),
            Some("I like apple pie.\n")
        );
        assert_eq!(report.output_claims[1].claim, "2");
        assert_eq!(report.output_claims[1].nearest_miss.as_deref(), Some("0\n"));
        assert!(
            report
                .output_claims
                .iter()
                .all(|claim| claim.observation.is_some())
        );
    }
}

#[cfg(test)]
mod resolved_reader_tests {
    use super::*;
    use crate::planner::profiles::python_cli::program_location::ProgramLocation;

    const TEST_TIMEOUT: Duration = Duration::from_secs(30);

    fn workspace(readme: &str, script: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("pyproject.toml"),
            "[project]\nname = \"app\"\nversion = \"0.1.0\"\n\n[project.scripts]\napp = \"app.main:main\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join("src/app")).unwrap();
        std::fs::write(dir.path().join("src/app/main.py"), script).unwrap();
        std::fs::write(dir.path().join("README.md"), readme).unwrap();
        dir
    }

    fn config(run_key: Option<&str>, freeze_binding: bool, request: &str) -> Config {
        Config::resolved(
            ProgramLocation {
                package: "app".to_string(),
                entrypoint: "src/app/main.py".to_string(),
            },
            vec!["app".to_string()],
            &["README.md".to_string()],
            TEST_TIMEOUT,
            run_key.map(str::to_string),
            freeze_binding,
            request.to_string(),
        )
    }

    fn run_report(root: &Path) -> Report {
        run(root, config(Some("run_start:1:0"), true, "")).unwrap()
    }

    const COUNT_SCRIPT: &str = r#"import argparse
import sys

parser = argparse.ArgumentParser(prog="app")
parser.add_argument("items", nargs="*")
args = parser.parse_args()
if args.items:
    print(f"count={len(args.items)}")
else:
    print(f"lines={len([line for line in sys.stdin.read().splitlines() if line])}")
"#;

    const COUNT_README: &str = "# app\n\n```console\n$ python3 src/app/main.py a b\ncount=2\n```\n";

    #[test]
    fn a3_comment_after_whitespace_is_not_an_argument_and_matching_comment_is_output() {
        let dir = workspace(
            "# app\n\n```console\n$ python3 src/app/main.py hello # count=1\n```\n",
            COUNT_SCRIPT,
        );

        let report = run_report(dir.path());

        assert!(report.ok, "{report:?}");
        assert_eq!(report.binding.cases[0].args, vec!["hello"]);
        assert_eq!(report.output_claims.len(), 1);
        assert!(report.output_claims[0].matched);
    }

    #[test]
    fn nonmatching_comment_is_unverified_partial_never_failed() {
        let dir = workspace(
            "# app\n\n```console\n$ python3 src/app/main.py hello # count=9\n```\n",
            COUNT_SCRIPT,
        );

        let report = run_report(dir.path());

        assert!(
            !report
                .failure_kinds
                .contains(&"cli_output_claims:observed_stdout_mismatch".to_string())
        );
        assert!(report.output_claims.iter().all(|claim| claim.matched));
        assert_eq!(
            report.resolved_unverified_output_lines,
            vec!["README.md:4".to_string()],
            "{report:?}"
        );
        assert_eq!(report.binding.cases[0].args, vec!["hello"]);
    }

    #[test]
    fn heading_comment_needs_blank_before_and_next_command_and_is_recorded() {
        let dir = workspace(
            "# app\n\n```console\n$ python3 src/app/main.py a\n\n# Next example\n$ python3 src/app/main.py a b\ncount=2\n```\n",
            COUNT_SCRIPT,
        );

        let report = run_report(dir.path());

        assert!(report.ok, "{report:?}");
        assert_eq!(
            report.resolved_heading_lines,
            vec!["README.md:6".to_string()]
        );
        assert!(report.resolved_unverified_output_lines.is_empty());
        assert_eq!(report.output_claims.len(), 1);
        assert!(report.output_claims[0].matched);
    }

    #[test]
    fn comment_with_only_one_heading_condition_is_unverified_not_heading() {
        for readme in [
            "# app\n\n```console\n$ python3 src/app/main.py a\n# Next example\n$ python3 src/app/main.py a b\ncount=2\n```\n",
            "# app\n\n```console\n$ python3 src/app/main.py a\n\n# Next example\n```\n",
        ] {
            let dir = workspace(readme, COUNT_SCRIPT);
            let report = run_report(dir.path());
            assert!(report.resolved_heading_lines.is_empty(), "{report:?}");
            assert!(
                !report.resolved_unverified_output_lines.is_empty(),
                "{report:?}"
            );
            assert!(
                report.output_claims.iter().all(|claim| claim.matched),
                "{report:?}"
            );
        }
    }

    #[test]
    fn unreadable_usage_only_does_not_stop_ok_but_unreadable_output_example_is_unverified() {
        let usage_only = workspace(
            "# app\n\n```console\n$ python3 src/app/main.py a b\ncount=2\n$ python3 src/app/main.py < missing.txt\n```\n",
            COUNT_SCRIPT,
        );
        let report = run_report(usage_only.path());
        assert!(report.ok, "{report:?}");
        assert_eq!(
            report.resolved_unverified_usage_only_lines,
            vec!["README.md:6".to_string()],
            "{report:?}"
        );
        assert!(report.resolved_unverified_output_lines.is_empty());

        let with_output = workspace(
            "# app\n\n```console\n$ python3 src/app/main.py a b\ncount=2\n$ python3 src/app/main.py < missing.txt\ncount=2\n```\n",
            COUNT_SCRIPT,
        );
        let report = run_report(with_output.path());
        assert!(!report.ok, "{report:?}");
        assert_eq!(
            report.resolved_unverified_output_lines,
            vec!["README.md:6".to_string()],
            "{report:?}"
        );
    }

    #[test]
    fn comment_after_unreadable_command_counts_as_unreadable_output_example() {
        let dir = workspace(
            "# app\n\n```console\n$ python3 src/app/main.py a b\ncount=2\n$ python3 src/app/main.py < missing.txt\n# count=2\n```\n",
            COUNT_SCRIPT,
        );

        let report = run_report(dir.path());

        assert!(
            report
                .resolved_unverified_output_lines
                .contains(&"README.md:6".to_string()),
            "{report:?}"
        );
        assert!(
            report.resolved_unverified_usage_only_lines.is_empty(),
            "{report:?}"
        );
    }

    #[test]
    fn other_commands_in_same_fence_are_not_counted() {
        let dir = workspace(
            "# app\n\n```console\npip install .\n$ python3 src/app/main.py a b\ncount=2\n```\n",
            COUNT_SCRIPT,
        );

        let report = run_report(dir.path());

        assert!(report.ok, "{report:?}");
        assert!(report.resolved_unverified_output_lines.is_empty());
        assert!(report.resolved_unverified_usage_only_lines.is_empty());
    }

    #[test]
    fn supported_shell_free_shapes_are_read() {
        let cases = [
            "# app\n\n```console\n$ cat data/input.txt | python3 src/app/main.py\nlines=2\n```\n",
            "# app\n\n```console\n$ python3 src/app/main.py < data/input.txt\nlines=2\n```\n",
            "# app\n\n```console\n$ printf 'a\\nb\\n' | python3 src/app/main.py\nlines=2\n```\n",
            "# app\n\n```console\n$ echo -e 'a\\nb' | python3 src/app/main.py\nlines=2\n```\n",
            "# app\n\n```console\n$ python3 src/app/main.py \\\n  a b\ncount=2\n```\n",
            "# app\n\n```console\n$ python3 src/app/main.py a\n$ python3 src/app/main.py a b\n\ncount=2\n```\n",
        ];
        for readme in cases {
            let dir = workspace(readme, COUNT_SCRIPT);
            std::fs::create_dir_all(dir.path().join("data")).unwrap();
            std::fs::write(dir.path().join("data/input.txt"), "a\nb\n").unwrap();
            let report = run_report(dir.path());
            assert!(report.ok, "readme={readme:?} report={report:?}");
            assert_eq!(report.output_claims.len(), 1, "{readme:?}");
            assert!(report.output_claims[0].matched, "{readme:?}");
        }
    }

    #[test]
    fn output_blocks_after_labels_or_other_fences_attach_to_the_command() {
        for readme in [
            "# app\n\n```sh\npython3 src/app/main.py a b\n```\n\nThis prints:\n\n```text\ncount=2\n```\n",
            "# app\n\n```sh\npython3 src/app/main.py a b\n```\n\nResult:\n\n~~~\ncount=2\n~~~\n",
            "# app\n\n```sh\npython3 src/app/main.py a b\n```\n\n出力:\n\n```\ncount=2\n```\n",
        ] {
            let dir = workspace(readme, COUNT_SCRIPT);
            let report = run_report(dir.path());
            assert!(report.ok, "readme={readme:?} report={report:?}");
            assert_eq!(report.output_claims.len(), 1);
            assert!(report.output_claims[0].matched);
        }
    }

    #[test]
    fn unsupported_pipeline_and_quoted_brackets() {
        let two_pipes = workspace(
            "# app\n\n```console\n$ printf 'a\\n' | cat | python3 src/app/main.py\nlines=1\n```\n",
            COUNT_SCRIPT,
        );
        let report = run_report(two_pipes.path());
        assert_eq!(
            report.resolved_unverified_output_lines,
            vec!["README.md:4".to_string()],
            "{report:?}"
        );

        let quoted = workspace(
            "# app\n\n```console\n$ python3 src/app/main.py '[x]'\ncount=1\n```\n",
            COUNT_SCRIPT,
        );
        let report = run_report(quoted.path());
        assert!(report.ok, "{report:?}");
        assert_eq!(report.binding.cases[0].args, vec!["[x]"]);
    }

    #[test]
    fn keyless_runs_require_a_run_key_without_persisting_binding() {
        let dir = workspace(COUNT_README, COUNT_SCRIPT);
        let report = run(dir.path(), config(None, true, "")).unwrap();
        assert!(!report.ok, "{report:?}");
        assert!(!report.binding_intact, "{report:?}");
        assert!(
            report
                .failure_kinds
                .contains(&"cli_case_binding:run_key_missing".to_string()),
            "{report:?}"
        );
        assert!(
            !dir.path()
                .join(".commandagent/evidence/cli-case-binding.json")
                .exists()
        );
    }

    #[test]
    fn unreadable_invocation_shapes_are_recorded_in_every_fence() {
        for shape in [
            "uv run app x",
            "python3.12 src/app/main.py x",
            "./src/app/main.py x",
            "py src/app/main.py x",
            "env PYTHONPATH=src python3 -m app.main x",
            "FOO=1 python3 src/app/main.py x",
            "cd . && python3 src/app/main.py x",
            "time app x",
            "% python3 src/app/main.py x",
            "> python3 src/app/main.py x",
        ] {
            let readme = format!(
                "# app\n\n```console\n$ python3 src/app/main.py a b\ncount=2\n```\n\n```console\n{shape}\n```\n"
            );
            let dir = workspace(&readme, COUNT_SCRIPT);
            let report = run_report(dir.path());
            assert!(report.ok, "{shape}: {report:?}");
            assert_eq!(
                report.resolved_unverified_usage_only_lines,
                vec!["README.md:9".to_string()],
                "{shape}: {report:?}"
            );
        }
        let dir = workspace(
            "# app\n\n```console\n$ python3 src/app/main.py a b\ncount=2\n```\n\n```console\nuv run app x\ncount=2\n```\n",
            COUNT_SCRIPT,
        );
        let report = run_report(dir.path());
        assert_eq!(
            report.resolved_unverified_output_lines,
            vec!["README.md:9".to_string()],
            "{report:?}"
        );

        let unclosed_command = workspace(
            "# app\n\n```console\n$ python3 src/app/main.py a b\ncount=2\n",
            COUNT_SCRIPT,
        );
        let report = run_report(unclosed_command.path());
        assert!(report.ok, "{report:?}");
        assert_eq!(report.output_claims.len(), 1);

        let unclosed_unreadable = workspace(
            "# app\n\n```console\n$ python3 src/app/main.py a b\ncount=2\n```\n\n```console\nuv run app x\n",
            COUNT_SCRIPT,
        );
        let report = run_report(unclosed_unreadable.path());
        assert_eq!(
            report.resolved_unverified_usage_only_lines,
            vec!["README.md:9".to_string()],
            "{report:?}"
        );
    }

    #[test]
    fn unreadable_attempt_inside_a_mixed_fence_is_recorded_not_dropped() {
        let dir = workspace(
            "# app\n\n```console\n$ python3 src/app/main.py a b\ncount=2\nuv run app x\n```\n",
            COUNT_SCRIPT,
        );
        let report = run_report(dir.path());
        assert!(
            report
                .resolved_unverified_usage_only_lines
                .contains(&"README.md:6".to_string()),
            "{report:?}"
        );
        let unreadable = report
            .binding
            .cases
            .iter()
            .find(|case| case.source == "README.md:6")
            .unwrap_or_else(|| panic!("missing unreadable case: {report:?}"));
        assert!(unreadable.unreadable.is_some(), "{unreadable:?}");
    }

    #[test]
    fn pip_install_fence_after_usage_only_example_is_not_expected_output() {
        let dir = workspace(
            "# app\n\n```console\n$ python3 src/app/main.py a b\n```\n\n```bash\npip install .\n```\n",
            COUNT_SCRIPT,
        );
        let report = run_report(dir.path());
        assert!(report.output_claims.is_empty(), "{report:?}");
        assert!(
            report.resolved_unverified_output_lines.is_empty(),
            "{report:?}"
        );
    }

    #[test]
    fn request_text_uses_the_same_reader_with_bare_prompts_and_inline_labels() {
        let dir = workspace(COUNT_README, COUNT_SCRIPT);
        let request = "Create:\n$ python3 src/app/main.py a b\ncount=2\n";
        let report = run(dir.path(), config(Some("run_start:1:0"), true, request)).unwrap();
        assert!(report.ok, "{report:?}");
        assert_eq!(report.output_claims.len(), 2, "{report:?}");
        assert!(report.output_claims.iter().all(|claim| claim.matched));

        let dir = workspace(COUNT_README, COUNT_SCRIPT);
        let request =
            "Create:\n\n```console\n$ python3 src/app/main.py a b\nOutput:\ncount=2\n```\n";
        let report = run(dir.path(), config(Some("run_start:1:0"), true, request)).unwrap();
        assert!(report.ok, "{report:?}");
        assert!(
            report
                .output_claims
                .iter()
                .any(|claim| claim.source.as_deref() == Some("request:4"))
        );

        let dir = workspace(COUNT_README, COUNT_SCRIPT);
        let request =
            "Create:\n\n```console\n$ python3 src/app/main.py < missing.txt\nexpected\n```\n";
        let report = run(dir.path(), config(Some("run_start:1:0"), true, request)).unwrap();
        assert_eq!(
            report.resolved_unverified_output_lines,
            vec!["request:4".to_string()],
            "{report:?}"
        );
    }

    #[test]
    fn extra_fences_after_correct_examples_do_not_break_the_reader() {
        let readme = "# app\n\n```console\n$ python3 src/app/main.py a b\ncount=2\n```\n\n```bash\npip install .\n```\n\n```bash\npytest\n```\n\n```bash\npython3 -m unittest discover\n```\n\n```text\nsrc/app/main.py\nREADME.md\n```\n\n```json\n{\"name\": \"app\"}\n```\n";
        let dir = workspace(readme, COUNT_SCRIPT);
        let report = run_report(dir.path());
        assert!(report.ok, "{report:?}");
        assert!(report.resolved_unverified_output_lines.is_empty());
        assert!(report.resolved_unverified_usage_only_lines.is_empty());
    }

    #[test]
    fn dollar_command_inline_and_pip_fence_after_usage_only_are_not_output() {
        let dir = workspace(
            "# app\n\n```console\n$ python3 src/app/main.py a b\ncount=2\n$ pip install .\n```\n",
            COUNT_SCRIPT,
        );
        let report = run_report(dir.path());
        assert!(report.ok, "{report:?}");

        let dir = workspace(
            "# app\n\n```console\n$ python3 src/app/main.py a b\n```\n\n```bash\npip install .\n```\n\n```console\n$ python3 src/app/main.py a b\ncount=2\n```\n",
            COUNT_SCRIPT,
        );
        let report = run_report(dir.path());
        assert!(report.ok, "{report:?}");
        assert_eq!(report.output_claims.len(), 1);
        assert!(report.output_claims[0].matched);
    }

    #[test]
    fn unlabeled_output_fence_mismatch_is_unverified_but_labeled_mismatch_fails() {
        let dir = workspace(
            "# app\n\n```console\n$ python3 src/app/main.py a b\n```\n\n```text\nwrong\n```\n",
            COUNT_SCRIPT,
        );
        let report = run_report(dir.path());
        assert!(report.output_claims.is_empty(), "{report:?}");
        assert_eq!(
            report.resolved_unverified_output_lines,
            vec!["README.md:4".to_string()],
            "{report:?}"
        );
        assert!(
            !report
                .failure_kinds
                .iter()
                .any(|kind| kind == "cli_output_claims:observed_stdout_mismatch")
        );

        let dir = workspace(
            "# app\n\n```console\n$ python3 src/app/main.py a b\n```\n\nOutput:\n\n```text\nwrong\n```\n",
            COUNT_SCRIPT,
        );
        let report = run_report(dir.path());
        assert_eq!(report.output_claims.len(), 1, "{report:?}");
        assert!(!report.output_claims[0].matched);
        assert!(report.resolved_unverified_output_lines.is_empty());

        let dir = workspace(
            "# app\n\n```console\n$ python3 src/app/main.py a b\n```\n\n```text\nwrong\n```\n",
            COUNT_SCRIPT,
        );
        let report = run(
            dir.path(),
            config(Some("run_start:1:0"), true, "")
                .with_prior_matched_sources(vec!["README.md:4".to_string()]),
        )
        .unwrap();
        assert_eq!(report.output_claims.len(), 1, "{report:?}");
        assert!(!report.output_claims[0].matched);
        assert!(report.resolved_unverified_output_lines.is_empty());
    }

    #[test]
    fn inline_output_label_is_skipped_and_keeps_claims_strict() {
        let dir = workspace(
            "# app\n\n```console\n$ python3 src/app/main.py a b\nOutput:\ncount=2\n```\n",
            COUNT_SCRIPT,
        );
        let report = run_report(dir.path());
        assert!(report.ok, "{report:?}");
        assert_eq!(report.output_claims.len(), 1);
        assert!(report.output_claims[0].matched);

        let dir = workspace(
            "# app\n\n```console\n$ python3 src/app/main.py a b\nOutput:\ncount=9\n```\n",
            COUNT_SCRIPT,
        );
        let report = run_report(dir.path());
        assert_eq!(report.output_claims.len(), 1, "{report:?}");
        assert!(!report.output_claims[0].matched);
        assert!(report.resolved_unverified_output_lines.is_empty());
    }

    #[test]
    fn observe_invocation_handles_large_stdin_without_deadlock_or_broken_pipe_failure() {
        let dir = workspace(
            COUNT_README,
            "import sys\ndata = sys.stdin.buffer.read()\nsys.stdout.buffer.write(data)\n",
        );
        let invocation = Invocation {
            entry: PathBuf::from("src/app/main.py"),
            launch_form: LaunchForm::DirectPath,
            console_script: None,
        };
        let payload = "x".repeat(800_000);
        let observation = observe_invocation(
            dir.path(),
            &invocation,
            &[],
            Some(&payload),
            TEST_TIMEOUT,
            "echo-large",
        )
        .unwrap();
        assert_eq!(observation.outcome, "exited", "{observation:?}");
        assert_eq!(observation.exit_code, Some(0));
        assert!(observation.stdout.total_bytes >= 800_000);
        assert!(observation.stdout.truncated);

        let dir = workspace(COUNT_README, "print('done')\n");
        let payload = "y".repeat(400_000);
        let observation = observe_invocation(
            dir.path(),
            &invocation,
            &[],
            Some(&payload),
            TEST_TIMEOUT,
            "ignore-stdin",
        )
        .unwrap();
        assert_eq!(observation.outcome, "exited", "{observation:?}");
        assert_eq!(observation.exit_code, Some(0));
        assert_eq!(observation.stdout.text, "done\n");

        let dir = workspace(COUNT_README, "import time\ntime.sleep(5)\n");
        let started = std::time::Instant::now();
        let observation = observe_invocation(
            dir.path(),
            &invocation,
            &[],
            Some(&payload),
            Duration::from_secs(1),
            "timeout-from-spawn",
        )
        .unwrap();
        assert_eq!(observation.outcome, "timed_out", "{observation:?}");
        assert!(started.elapsed() < Duration::from_secs(4));
    }
}
