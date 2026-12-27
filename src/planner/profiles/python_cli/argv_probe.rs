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

pub(crate) fn write_zero_binding_record(root: &Path, run_key: &str) -> anyhow::Result<()> {
    let path = evidence_dir(root).join("cli-case-binding.json");
    if path.exists()
        && let Ok(bytes) = std::fs::read(&path)
        && let Ok(existing) = serde_json::from_slice::<CaseBinding>(&bytes)
        && existing.run_key.as_deref() == Some(run_key)
    {
        return Ok(());
    }
    let binding = CaseBinding {
        entry: String::new(),
        cases: Vec::new(),
        launch_form: LaunchForm::DirectPath,
        console_script: None,
        run_key: Some(run_key.to_string()),
    };
    write_json(
        root,
        &evidence_relative(root, "cli-case-binding.json"),
        &binding,
    )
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
    #[serde(default, skip_serializing_if = "is_false")]
    pub matched_once: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub(crate) strict: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unverified_lines: Vec<String>,
    #[serde(skip)]
    pub(crate) resolved_unverified_output_lines: Vec<String>,
    #[serde(skip)]
    pub(crate) resolved_unverified_usage_only_lines: Vec<String>,
    #[serde(skip)]
    pub(crate) resolved_heading_lines: Vec<String>,
    #[serde(skip)]
    pub(crate) resolved_fence_unverified_lines: Vec<String>,
    #[serde(skip)]
    pub(crate) resolved_read_as_command_lines: Vec<String>,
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
        unverified_lines: Vec::new(),
        resolved_unverified_output_lines: Vec::new(),
        resolved_unverified_usage_only_lines: Vec::new(),
        resolved_heading_lines: Vec::new(),
        resolved_fence_unverified_lines: Vec::new(),
        resolved_read_as_command_lines: Vec::new(),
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
                matched_once: false,
                strict: false,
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
            matched_once: false,
            strict: false,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExampleResult {
    Matched,
    Mismatched,
    NotVerified,
    UsageOnly,
    P3Line,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LineKind {
    ReadInvocation,
    UnreadableInvocation(String),
    NamePathArgument,
    Other,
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
    result: ExampleResult,
    strict: bool,
    p3: bool,
    output_context: bool,
    shell_next_fence: bool,
    fence_location: Option<String>,
    from_output_region: bool,
    unowned_lines: Vec<String>,
}

impl ResolvedExample {
    fn new(source: &str, line: usize, raw: String) -> Self {
        Self {
            line,
            source: source.to_string(),
            raw,
            invocation: None,
            args: Vec::new(),
            stdin: None,
            expected: Vec::new(),
            comments: Vec::new(),
            unreadable: None,
            result: ExampleResult::NotVerified,
            strict: false,
            p3: false,
            output_context: false,
            shell_next_fence: false,
            fence_location: None,
            from_output_region: false,
            unowned_lines: Vec::new(),
        }
    }
}

#[derive(Debug, Default)]
struct ResolvedReadme {
    examples: Vec<ResolvedExample>,
    headings: Vec<String>,
}

const DEFAULT_UNREADABLE_REASON: &str = "put the run command in its own fenced block with `$ `";

fn resolved_location(source: &str, line: usize) -> String {
    format!("{source}:{line}")
}

fn is_shell_fence_name(info: Option<&str>) -> bool {
    let Some(info) = info else {
        return false;
    };
    let first = info
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(first.as_str(), "bash" | "sh" | "shell" | "zsh" | "console")
}

fn fence_has_non_shell_info(info: Option<&str>) -> bool {
    info.is_some_and(|value| !value.trim().is_empty()) && !is_shell_fence_name(info)
}

#[derive(Debug, Clone)]
struct ScanToken {
    text: String,
    command_position: bool,
}

fn scan_line_tokens(line: &str) -> Vec<ScanToken> {
    let clean = split_resolved_comment(line).0;
    let mut clean = clean.trim();
    if let Some(rest) = clean.strip_prefix("$ ") {
        clean = rest.trim();
    }
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut command_position = true;
    let mut chars = clean.chars().peekable();
    let flush = |current: &mut String, command_position: &mut bool, tokens: &mut Vec<ScanToken>| {
        if !current.is_empty() {
            tokens.push(ScanToken {
                text: std::mem::take(current),
                command_position: *command_position,
            });
            *command_position = false;
        }
    };
    while let Some(ch) = chars.next() {
        match ch {
            '\'' | '"' => {
                // Split inside quotes with the same separators as outside.
            }
            '\\' => {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            c if c.is_whitespace() => flush(&mut current, &mut command_position, &mut tokens),
            '$' => {
                if chars.peek() == Some(&'(') {
                    flush(&mut current, &mut command_position, &mut tokens);
                    chars.next();
                    command_position = true;
                } else {
                    current.push('$');
                }
            }
            '(' | ')' | ';' | '&' | '|' | '<' | '>' | '`' => {
                flush(&mut current, &mut command_position, &mut tokens);
                command_position = true;
            }
            _ => current.push(ch),
        }
    }
    flush(&mut current, &mut command_position, &mut tokens);
    tokens
}

#[derive(Debug, Clone)]
struct LineFacts {
    tokens: Vec<ScanToken>,
    touches_entry: bool,
    touches_module: bool,
    touches_plain_name: bool,
    starts_plain_name: bool,
    name_path_argument: bool,
    path_name_command: bool,
}

fn raw_token_is_path_like(token: &str) -> bool {
    let raw = token.replace('\\', "/");
    raw.contains('/') || raw.to_ascii_lowercase().ends_with(".exe")
}

fn line_facts(line: &str, location: &ProgramLocation, console_scripts: &[String]) -> LineFacts {
    let tokens = scan_line_tokens(line);
    let entry = location.entrypoint.trim_start_matches("./");
    let module = launch_form::module_of(&location.entrypoint);
    let package = location.package.as_str();
    let mut facts = LineFacts {
        tokens: tokens.clone(),
        touches_entry: false,
        touches_module: false,
        touches_plain_name: false,
        starts_plain_name: false,
        name_path_argument: false,
        path_name_command: false,
    };
    for (index, token) in tokens.iter().enumerate() {
        let normalized = normalized_invocation_token(&token.text);
        let path_like = raw_token_is_path_like(&token.text);
        let entry_match = token_matches_entry(&token.text, entry);
        let module_match = normalized == module;
        let plain_name = !path_like
            && (normalized == package
                || console_scripts.iter().any(|script| script == &normalized));
        if entry_match {
            facts.touches_entry = true;
        }
        if module_match {
            facts.touches_module = true;
        }
        if plain_name {
            facts.touches_plain_name = true;
        }
        if path_like {
            let basename = token_basename(&token.text);
            let name_match =
                basename == package || console_scripts.iter().any(|script| script == &basename);
            if name_match {
                if token.command_position {
                    facts.path_name_command = true;
                } else {
                    facts.name_path_argument = true;
                }
            }
        }
        if index == 0
            && (plain_name
                || (path_like && {
                    let basename = token_basename(&token.text);
                    basename == package || console_scripts.iter().any(|script| script == &basename)
                }))
        {
            facts.starts_plain_name = true;
        }
    }
    facts
}

fn normalize_unreadable_reason(reason: String) -> String {
    if matches!(
        reason.as_str(),
        "unsupported CLI invocation form" | "other file"
    ) {
        DEFAULT_UNREADABLE_REASON.to_string()
    } else {
        reason
    }
}

fn classify_line(
    root: &Path,
    location: &ProgramLocation,
    console_scripts: &[String],
    source_label: &str,
    line_no: usize,
    raw_line: &str,
    fence_info: Option<&str>,
) -> LineKind {
    let trimmed = raw_line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') || is_output_label(trimmed) {
        return LineKind::Other;
    }
    let facts = line_facts(trimmed, location, console_scripts);
    let dollar_line = trimmed.starts_with("$ ");
    if !dollar_line && facts.tokens.len() == 1 && fence_has_non_shell_info(fence_info) {
        return LineKind::Other;
    }
    let touches_invocation = facts.touches_entry
        || facts.touches_module
        || facts.touches_plain_name
        || facts.path_name_command;
    if !touches_invocation {
        if facts.name_path_argument {
            return LineKind::NamePathArgument;
        }
        return LineKind::Other;
    }
    match parse_resolved_command(
        root,
        location,
        console_scripts,
        source_label,
        line_no,
        raw_line,
    ) {
        Ok(_) => LineKind::ReadInvocation,
        Err(reason) => LineKind::UnreadableInvocation(normalize_unreadable_reason(reason)),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnderOtherKind {
    NotVerified,
    P3,
    Other,
}

fn classify_under_other_line(
    line: &str,
    location: &ProgramLocation,
    console_scripts: &[String],
) -> UnderOtherKind {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') || is_output_label(trimmed) {
        return UnderOtherKind::Other;
    }
    let facts = line_facts(trimmed, location, console_scripts);
    if (facts.tokens.len() >= 2 && (facts.touches_entry || facts.touches_module))
        || facts.starts_plain_name
    {
        return UnderOtherKind::NotVerified;
    }
    if facts.touches_entry
        || facts.touches_module
        || facts.touches_plain_name
        || facts.name_path_argument
        || facts.path_name_command
    {
        return UnderOtherKind::P3;
    }
    UnderOtherKind::Other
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

fn normalized_invocation_token(token: &str) -> String {
    token
        .trim_matches(['\'', '"'])
        .trim_start_matches("./")
        .replace('\\', "/")
}

fn token_matches_entry(token: &str, entry: &str) -> bool {
    let token = normalized_invocation_token(token);
    token == entry || token.ends_with(&format!("/{entry}"))
}

fn token_basename(token: &str) -> String {
    let token = normalized_invocation_token(token);
    let basename = token.rsplit('/').next().unwrap_or(&token);
    basename
        .strip_suffix(".exe")
        .unwrap_or(basename)
        .to_string()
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
    let mut example = ResolvedExample::new(source_label, line_no, raw_line.trim().to_string());
    example.invocation = Some(invocation);
    example.args = args;
    example.stdin = stdin_text;
    Ok((example, inline_comment))
}

fn logical_resolved_lines(body: &[(usize, String)]) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut index = 0usize;
    while index < body.len() {
        let line_no = body[index].0;
        let mut merged = body[index].1.clone();
        while !merged.trim_start().starts_with('#') && merged.trim_end().ends_with('\\') {
            let trimmed = merged.trim_end();
            merged = trimmed[..trimmed.len() - 1].to_string();
            index += 1;
            if index >= body.len() {
                break;
            }
            merged.push_str(&body[index].1);
        }
        out.push((line_no, merged));
        index += 1;
    }
    out
}

struct ResolvedBlock {
    body: Vec<(usize, String)>,
    fenced: bool,
    info: Option<String>,
    opening_line: usize,
    labeled_before: bool,
}

struct ResolvedReader<'a> {
    root: &'a Path,
    location: &'a ProgramLocation,
    console_scripts: &'a [String],
    source_label: &'a str,
}

fn extract_resolved_blocks(raw: &[&str]) -> Vec<ResolvedBlock> {
    let mut blocks = Vec::new();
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
            let opening_indent = raw[index]
                .chars()
                .take_while(|ch| ch.is_whitespace())
                .collect::<String>();
            let body = raw[index + 1..content_end]
                .iter()
                .enumerate()
                .map(|(offset, line)| {
                    (
                        index + 2 + offset,
                        line.strip_prefix(&opening_indent)
                            .unwrap_or(line)
                            .to_string(),
                    )
                })
                .collect::<Vec<_>>();
            let info = trimmed[run..].trim().to_string();
            blocks.push(ResolvedBlock {
                body,
                fenced: true,
                info: Some(info),
                opening_line: index + 1,
                labeled_before: label_pending,
            });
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
            let mut body = vec![(index + 1, raw[index].to_string())];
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
                body.push((next + 1, raw[next].to_string()));
                next += 1;
            }
            blocks.push(ResolvedBlock {
                body,
                fenced: false,
                info: None,
                opening_line: index + 1,
                labeled_before: label_pending,
            });
            label_pending = false;
            index = next;
            continue;
        }
        label_pending = false;
        index += 1;
    }
    blocks
}

fn next_line_is_read_command(
    root: &Path,
    location: &ProgramLocation,
    console_scripts: &[String],
    source_label: &str,
    lines: &[(usize, String)],
    pos: usize,
    fence_info: Option<&str>,
) -> bool {
    let Some((line_no, line)) = lines.get(pos + 1) else {
        return false;
    };
    if *line_no != lines[pos].0 + 1 {
        return false;
    }
    matches!(
        classify_line(
            root,
            location,
            console_scripts,
            source_label,
            *line_no,
            line,
            fence_info
        ),
        LineKind::ReadInvocation
    )
}

fn add_example_comment(example: &mut ResolvedExample, line_no: usize, trimmed: &str) {
    let body = trimmed
        .strip_prefix("# ")
        .unwrap_or_else(|| trimmed.strip_prefix('#').unwrap_or(trimmed))
        .trim()
        .to_string();
    example.comments.push(ResolvedComment {
        line: line_no,
        body,
    });
    if example.unreadable.is_some() {
        example.output_context = true;
    }
}

fn attach_block_output(
    example: &mut ResolvedExample,
    lines: &[(usize, String)],
    strict: bool,
    fence_location: Option<String>,
    shell_next_fence: bool,
) -> bool {
    let mut attached = false;
    for (line_no, line) in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('#') {
            add_example_comment(example, *line_no, trimmed);
            attached = true;
            continue;
        }
        if is_output_label(trimmed) {
            example.strict = true;
            continue;
        }
        example.expected.push(line.trim_end().to_string());
        attached = true;
    }
    if strict {
        example.strict = true;
    }
    if shell_next_fence {
        example.shell_next_fence = true;
        if let Some(location) = fence_location {
            example.fence_location = Some(location);
        }
    }
    attached
}

fn push_unreadable_example(
    out: &mut ResolvedReadme,
    source_label: &str,
    line_no: usize,
    raw_line: &str,
    reason: String,
    line_without_prompt: &str,
    output_context: bool,
) -> usize {
    let mut example = ResolvedExample::new(source_label, line_no, raw_line.trim().to_string());
    example.unreadable = Some(reason);
    example.output_context = output_context;
    let (_, inline_comment) = split_resolved_comment(line_without_prompt);
    if let Some(comment) = inline_comment {
        example.comments.push(ResolvedComment {
            line: line_no,
            body: comment,
        });
        example.output_context = true;
    }
    let index = out.examples.len();
    out.examples.push(example);
    index
}

fn push_p3_example(
    out: &mut ResolvedReadme,
    source_label: &str,
    line_no: usize,
    line: &str,
) -> usize {
    let mut example = ResolvedExample::new(source_label, line_no, line.trim().to_string());
    example.p3 = true;
    example.unreadable =
        Some("unverified line: project path appears as an argument of another command".to_string());
    let index = out.examples.len();
    out.examples.push(example);
    index
}

fn push_under_other_not_verified_example(
    out: &mut ResolvedReadme,
    source_label: &str,
    line_no: usize,
    line: &str,
) -> usize {
    let mut example = ResolvedExample::new(source_label, line_no, line.trim().to_string());
    example.unreadable = Some("unverified line: invocation under another command".to_string());
    example.output_context = true;
    let index = out.examples.len();
    out.examples.push(example);
    index
}

enum Owner {
    None,
    Read(usize),
    Unreadable(usize),
    Unowned(usize),
    Other,
}

fn pending_from_last(out: &ResolvedReadme, last_new: Option<usize>) -> Option<usize> {
    last_new.and_then(|idx| {
        let example = out.examples.get(idx)?;
        (!example.p3
            && (example.invocation.is_some() || example.unreadable.is_some())
            && example.expected.is_empty()
            && example.comments.is_empty()
            && !example.output_context
            && example.unowned_lines.is_empty())
        .then_some(idx)
    })
}

fn add_unowned_line(example: &mut ResolvedExample, source_label: &str, line_no: usize) {
    let location = resolved_location(source_label, line_no);
    if !example.unowned_lines.contains(&location) {
        example.unowned_lines.push(location);
    }
}

fn mark_example_unowned(
    out: &mut ResolvedReadme,
    idx: usize,
    source_label: &str,
    lines: &[(usize, String)],
) {
    if let Some(example) = out.examples.get_mut(idx) {
        for (line_no, _) in lines {
            add_unowned_line(example, source_label, *line_no);
        }
    }
}

fn dollar_line_is_unowned_content(trimmed: &str) -> bool {
    let Some(rest) = trimmed.strip_prefix("$ ") else {
        return false;
    };
    let clean = split_resolved_comment(rest.trim()).0;
    let first = clean.split_whitespace().next().unwrap_or_default();
    if first.is_empty() {
        return true;
    }
    !first.chars().any(|ch| ch.is_ascii_alphabetic())
}

struct LeadingScan {
    found_command: bool,
    has_unowned_dollar: bool,
    lines: Vec<(usize, String)>,
}

fn scan_leading_unowned(
    reader: &ResolvedReader<'_>,
    lines: &[(usize, String)],
    fence_info: Option<&str>,
) -> LeadingScan {
    let mut scan = LeadingScan {
        found_command: false,
        has_unowned_dollar: false,
        lines: Vec::new(),
    };
    for (line_no, line) in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || is_output_label(trimmed) {
            continue;
        }
        if trimmed.starts_with("$ ") {
            if dollar_line_is_unowned_content(trimmed) {
                scan.has_unowned_dollar = true;
                scan.lines.push((*line_no, line.clone()));
                continue;
            }
            scan.found_command = true;
            break;
        }
        match classify_line(
            reader.root,
            reader.location,
            reader.console_scripts,
            reader.source_label,
            *line_no,
            line,
            fence_info,
        ) {
            LineKind::ReadInvocation | LineKind::UnreadableInvocation(_) => {
                scan.found_command = true;
                break;
            }
            _ => scan.lines.push((*line_no, line.clone())),
        }
    }
    scan
}

fn last_active_example(out: &ResolvedReadme, from: usize) -> Option<usize> {
    (from..out.examples.len()).rev().find(|&idx| {
        let example = &out.examples[idx];
        !example.p3 && (example.invocation.is_some() || example.unreadable.is_some())
    })
}

fn process_dollar_block(
    reader: &ResolvedReader<'_>,
    block: &ResolvedBlock,
    lines: &[(usize, String)],
    out: &mut ResolvedReadme,
    previous_example: Option<usize>,
) -> Option<usize> {
    let root = reader.root;
    let location = reader.location;
    let console_scripts = reader.console_scripts;
    let source_label = reader.source_label;
    let mut owner = Owner::None;
    let mut last_new = None;
    let mut last_was_blank = true;
    for (pos, (line_no, line)) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            last_was_blank = true;
            continue;
        }
        if trimmed.starts_with("$ ") && dollar_line_is_unowned_content(trimmed) {
            let target = match owner {
                Owner::Read(idx) | Owner::Unreadable(idx) | Owner::Unowned(idx) => Some(idx),
                Owner::None | Owner::Other => previous_example,
            };
            if let Some(idx) = target {
                if let Some(example) = out.examples.get_mut(idx) {
                    add_unowned_line(example, source_label, *line_no);
                }
                owner = Owner::Unowned(idx);
            } else {
                owner = Owner::Other;
            }
            last_was_blank = false;
            continue;
        }
        if trimmed.starts_with("$ ") {
            let kind = classify_line(
                root,
                location,
                console_scripts,
                source_label,
                *line_no,
                line,
                block.info.as_deref(),
            );
            match kind {
                LineKind::ReadInvocation => {
                    if let Ok((mut example, inline_comment)) = parse_resolved_command(
                        root,
                        location,
                        console_scripts,
                        source_label,
                        *line_no,
                        line,
                    ) {
                        if let Some(comment) = inline_comment {
                            example.comments.push(ResolvedComment {
                                line: *line_no,
                                body: comment,
                            });
                        }
                        let idx = out.examples.len();
                        out.examples.push(example);
                        owner = Owner::Read(idx);
                        last_new = Some(idx);
                    } else {
                        owner = Owner::Other;
                    }
                }
                LineKind::UnreadableInvocation(reason) => {
                    let code = trimmed.strip_prefix("$ ").unwrap_or(trimmed).trim();
                    let idx = push_unreadable_example(
                        out,
                        source_label,
                        *line_no,
                        line,
                        reason,
                        code,
                        false,
                    );
                    owner = Owner::Unreadable(idx);
                    last_new = Some(idx);
                }
                LineKind::NamePathArgument => {
                    push_p3_example(out, source_label, *line_no, line);
                    owner = Owner::Other;
                }
                LineKind::Other => {
                    owner = Owner::Other;
                }
            }
            last_was_blank = false;
            continue;
        }
        match owner {
            Owner::Read(idx) | Owner::Unreadable(idx) => {
                if trimmed.starts_with('#') {
                    if last_was_blank
                        && block.fenced
                        && next_line_is_read_command(
                            root,
                            location,
                            console_scripts,
                            source_label,
                            lines,
                            pos,
                            block.info.as_deref(),
                        )
                    {
                        out.headings.push(resolved_location(source_label, *line_no));
                    } else if let Some(example) = out.examples.get_mut(idx) {
                        add_example_comment(example, *line_no, trimmed);
                    }
                    last_was_blank = false;
                    continue;
                }
                if is_output_label(trimmed) {
                    if let Some(example) = out.examples.get_mut(idx) {
                        example.strict = true;
                    }
                    last_was_blank = false;
                    continue;
                }
                if let Some(example) = out.examples.get_mut(idx) {
                    example.expected.push(line.trim_end().to_string());
                    if matches!(owner, Owner::Read(_)) {
                        example.strict = true;
                    }
                }
                last_was_blank = false;
            }
            Owner::Unowned(idx) => {
                if !trimmed.starts_with('#')
                    && !is_output_label(trimmed)
                    && let Some(example) = out.examples.get_mut(idx)
                {
                    add_unowned_line(example, source_label, *line_no);
                }
                last_was_blank = false;
            }
            Owner::Other => {
                if trimmed.starts_with('#') || is_output_label(trimmed) {
                    last_was_blank = false;
                    continue;
                }
                let kind = classify_under_other_line(trimmed, location, console_scripts);
                match kind {
                    UnderOtherKind::NotVerified => {
                        push_under_other_not_verified_example(out, source_label, *line_no, line);
                    }
                    UnderOtherKind::P3 => {
                        push_p3_example(out, source_label, *line_no, line);
                    }
                    UnderOtherKind::Other => {}
                }
                last_was_blank = false;
            }
            Owner::None => {
                if trimmed.starts_with('#') || is_output_label(trimmed) {
                    last_was_blank = false;
                    continue;
                }
                let kind = classify_line(
                    root,
                    location,
                    console_scripts,
                    source_label,
                    *line_no,
                    line,
                    block.info.as_deref(),
                );
                match kind {
                    LineKind::ReadInvocation => {
                        if let Ok((mut example, inline_comment)) = parse_resolved_command(
                            root,
                            location,
                            console_scripts,
                            source_label,
                            *line_no,
                            line,
                        ) {
                            if let Some(comment) = inline_comment {
                                example.comments.push(ResolvedComment {
                                    line: *line_no,
                                    body: comment,
                                });
                            }
                            let idx = out.examples.len();
                            out.examples.push(example);
                            owner = Owner::Read(idx);
                            last_new = Some(idx);
                        } else {
                            owner = Owner::Other;
                        }
                    }
                    LineKind::UnreadableInvocation(reason) => {
                        let code = trimmed.strip_prefix("$ ").unwrap_or(trimmed).trim();
                        let idx = push_unreadable_example(
                            out,
                            source_label,
                            *line_no,
                            line,
                            reason,
                            code,
                            false,
                        );
                        owner = Owner::Unreadable(idx);
                        last_new = Some(idx);
                    }
                    LineKind::NamePathArgument => {
                        push_p3_example(out, source_label, *line_no, line);
                        owner = Owner::Other;
                    }
                    LineKind::Other => {
                        owner = Owner::Other;
                    }
                }
                last_was_blank = false;
            }
        }
    }
    pending_from_last(out, last_new)
}

fn process_no_dollar_block(
    reader: &ResolvedReader<'_>,
    block: &ResolvedBlock,
    lines: &[(usize, String)],
    out: &mut ResolvedReadme,
    from_next_shell_fence: bool,
) -> Option<usize> {
    let root = reader.root;
    let location = reader.location;
    let console_scripts = reader.console_scripts;
    let source_label = reader.source_label;
    let mut owner: Option<usize> = None;
    let mut last_new = None;
    let mut last_was_blank = true;
    for (pos, (line_no, line)) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            last_was_blank = true;
            continue;
        }
        if trimmed.starts_with('#') {
            if let Some(idx) = owner {
                if last_was_blank
                    && block.fenced
                    && next_line_is_read_command(
                        root,
                        location,
                        console_scripts,
                        source_label,
                        lines,
                        pos,
                        block.info.as_deref(),
                    )
                {
                    out.headings.push(resolved_location(source_label, *line_no));
                } else if let Some(example) = out.examples.get_mut(idx) {
                    add_example_comment(example, *line_no, trimmed);
                }
            }
            last_was_blank = false;
            continue;
        }
        if is_output_label(trimmed) {
            if let Some(idx) = owner
                && let Some(example) = out.examples.get_mut(idx)
            {
                example.strict = true;
            }
            last_was_blank = false;
            continue;
        }
        let kind = classify_line(
            root,
            location,
            console_scripts,
            source_label,
            *line_no,
            line,
            block.info.as_deref(),
        );
        match kind {
            LineKind::ReadInvocation => {
                let facts = line_facts(trimmed, location, console_scripts);
                let from_output_region =
                    (owner.is_some() || from_next_shell_fence) && facts.starts_plain_name;
                match parse_resolved_command(
                    root,
                    location,
                    console_scripts,
                    source_label,
                    *line_no,
                    line,
                ) {
                    Ok((mut example, inline_comment)) => {
                        example.from_output_region = from_output_region;
                        if let Some(comment) = inline_comment {
                            example.comments.push(ResolvedComment {
                                line: *line_no,
                                body: comment,
                            });
                        }
                        let idx = out.examples.len();
                        out.examples.push(example);
                        owner = Some(idx);
                        last_new = Some(idx);
                    }
                    Err(reason) => {
                        let idx = push_unreadable_example(
                            out,
                            source_label,
                            *line_no,
                            line,
                            normalize_unreadable_reason(reason),
                            trimmed,
                            owner.is_some(),
                        );
                        owner = Some(idx);
                        last_new = Some(idx);
                    }
                }
                last_was_blank = false;
            }
            LineKind::UnreadableInvocation(reason) => {
                let output_context = owner.is_some();
                let idx = push_unreadable_example(
                    out,
                    source_label,
                    *line_no,
                    line,
                    reason,
                    trimmed,
                    output_context,
                );
                owner = Some(idx);
                last_new = Some(idx);
                last_was_blank = false;
            }
            LineKind::NamePathArgument => {
                if let Some(idx) = owner {
                    if let Some(example) = out.examples.get_mut(idx) {
                        example.expected.push(line.trim_end().to_string());
                        if example.unreadable.is_some() {
                            example.output_context = true;
                        }
                    }
                } else {
                    push_p3_example(out, source_label, *line_no, line);
                }
                last_was_blank = false;
            }
            LineKind::Other => {
                if let Some(idx) = owner {
                    if let Some(example) = out.examples.get_mut(idx) {
                        example.expected.push(line.trim_end().to_string());
                        if example.unreadable.is_some() {
                            example.output_context = true;
                        }
                    }
                } else {
                    // Other lines are dropped only in a standalone fence without
                    // any invocation (or under another command / outside fences).
                }
                last_was_blank = false;
            }
        }
    }
    pending_from_last(out, last_new)
}

fn parse_resolved_text(
    root: &Path,
    location: &ProgramLocation,
    console_scripts: &[String],
    text: &str,
    source_label: &str,
) -> ResolvedReadme {
    let raw = text.lines().collect::<Vec<_>>();
    let blocks = extract_resolved_blocks(&raw);
    let reader = ResolvedReader {
        root,
        location,
        console_scripts,
        source_label,
    };
    let mut out = ResolvedReadme::default();
    let mut pending: Option<usize> = None;
    let mut previous_example: Option<usize> = None;
    for block in blocks {
        let lines = logical_resolved_lines(&block.body);
        if block.labeled_before {
            let target = pending.or_else(|| {
                out.examples.iter().rposition(|example| {
                    example.invocation.is_some() || example.unreadable.is_some()
                })
            });
            if let Some(idx) = target
                && let Some(example) = out.examples.get_mut(idx)
            {
                attach_block_output(example, &lines, true, None, false);
                previous_example = Some(idx);
            }
            pending = None;
            continue;
        }
        let has_dollar = if block.fenced {
            lines
                .iter()
                .any(|(_, line)| line.trim_start().starts_with("$ "))
        } else {
            lines
                .first()
                .is_some_and(|(_, line)| line.trim_start().starts_with("$ "))
        };
        let before = out.examples.len();
        let leading = scan_leading_unowned(&reader, &lines, block.info.as_deref());
        if has_dollar {
            if !leading.lines.is_empty()
                && (leading.found_command || leading.has_unowned_dollar)
                && let Some(prev) = previous_example
            {
                mark_example_unowned(&mut out, prev, source_label, &leading.lines);
            }
            pending = process_dollar_block(&reader, &block, &lines, &mut out, previous_example);
            previous_example = last_active_example(&out, before);
            continue;
        }
        if !block.fenced {
            continue;
        }
        if !leading.lines.is_empty()
            && leading.found_command
            && let Some(prev) = previous_example
        {
            mark_example_unowned(&mut out, prev, source_label, &leading.lines);
        }
        let shell = is_shell_fence_name(block.info.as_deref());
        let mut from_next_shell_fence = false;
        if let Some(pidx) = pending {
            if shell {
                let has_project_call = lines.iter().any(|(line_no, line)| {
                    let trimmed = line.trim();
                    if trimmed.is_empty() || trimmed.starts_with('#') || is_output_label(trimmed) {
                        return false;
                    }
                    matches!(
                        classify_line(
                            root,
                            location,
                            console_scripts,
                            source_label,
                            *line_no,
                            line,
                            block.info.as_deref(),
                        ),
                        LineKind::ReadInvocation | LineKind::UnreadableInvocation(_)
                    )
                });
                if !has_project_call {
                    if let Some(example) = out.examples.get_mut(pidx) {
                        attach_block_output(
                            example,
                            &lines,
                            false,
                            Some(resolved_location(source_label, block.opening_line)),
                            true,
                        );
                    }
                    pending = None;
                    previous_example = Some(pidx);
                    continue;
                }
                from_next_shell_fence = true;
            } else if let Some(example) = out.examples.get_mut(pidx) {
                attach_block_output(example, &lines, false, None, false);
                pending = None;
                previous_example = Some(pidx);
                continue;
            }
        }
        pending = process_no_dollar_block(&reader, &block, &lines, &mut out, from_next_shell_fence);
        previous_example = last_active_example(&out, before);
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
        matched_once: false,
        strict: example.strict,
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
        matched_once: false,
        strict: false,
    }
}

#[derive(Debug, Clone)]
struct FrozenBindingResolution {
    binding: CaseBinding,
    binding_intact: bool,
    matched_once_by_example: Vec<bool>,
    strict_by_example: Vec<bool>,
    case_index_by_example: Vec<Option<usize>>,
}

fn source_file_name(source: &str) -> &str {
    source
        .rsplit_once(':')
        .map(|(file, _)| file)
        .unwrap_or(source)
}

fn line_sequence_retained(frozen: &[String], current: &[String]) -> bool {
    let mut index = 0usize;
    for line in current {
        if index < frozen.len() && frozen[index] == *line {
            index += 1;
        }
    }
    index == frozen.len()
}

fn example_comment_bodies(example: &ResolvedExample) -> Vec<String> {
    example
        .comments
        .iter()
        .map(|comment| comment.body.clone())
        .collect()
}

fn frozen_case_retained(
    frozen: &BoundCase,
    example: &ResolvedExample,
    binding: &CaseBinding,
) -> bool {
    if source_file_name(&frozen.source) != source_file_name(&example.source) {
        return false;
    }
    if let Some(raw) = &frozen.raw
        && example.raw != *raw
    {
        return false;
    }
    if !line_sequence_retained(&frozen.expected_stdout, &example.expected) {
        return false;
    }
    if !line_sequence_retained(&frozen.comments, &example_comment_bodies(example)) {
        return false;
    }
    if frozen.unreadable.is_some() {
        return true;
    }
    if example.unreadable.is_some() {
        return false;
    }
    let Some(invocation) = example.invocation.as_ref() else {
        return false;
    };
    if frozen.args != example.args || frozen.stdin != example.stdin {
        return false;
    }
    if frozen.launch_form != Some(invocation.launch_form)
        || frozen.console_script != invocation.console_script
    {
        return false;
    }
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
    true
}

fn frozen_case_exact(frozen: &BoundCase, example: &ResolvedExample, binding: &CaseBinding) -> bool {
    source_file_name(&frozen.source) == source_file_name(&example.source)
        && frozen.raw.as_deref() == Some(example.raw.as_str())
        && frozen.expected_stdout == example.expected
        && frozen.comments == example_comment_bodies(example)
        && frozen_case_retained(frozen, example, binding)
}

fn activate_frozen_case(frozen: &mut BoundCase, example: &ResolvedExample, location: &str) {
    frozen.source = location.to_string();
    if frozen.unreadable.is_some()
        && example.unreadable.is_none()
        && let Some(invocation) = example.invocation.as_ref()
    {
        frozen.args = example.args.clone();
        frozen.stdin = example.stdin.clone();
        frozen.launch_form = Some(invocation.launch_form);
        frozen.console_script = invocation.console_script.clone();
        frozen.unreadable = None;
    }
    frozen.expected_stdout = example.expected.clone();
    frozen.comments = example_comment_bodies(example);
    frozen.strict = frozen.strict || example.strict;
    frozen.raw = Some(example.raw.clone());
}

fn unique_example_id(cases: &[BoundCase], counter: &mut usize) -> String {
    loop {
        let candidate = format!("example-{}", *counter);
        *counter += 1;
        if !cases.iter().any(|case| case.id == candidate) {
            return candidate;
        }
    }
}

fn freeze_resolved_binding(
    root: &Path,
    candidate: &CaseBinding,
    readme: &ResolvedReadme,
    run_key: Option<&str>,
    prior_check_ran: bool,
) -> anyhow::Result<FrozenBindingResolution> {
    let example_count = readme.examples.len();
    let none_matches = vec![false; example_count];
    let none_strict = vec![false; example_count];
    let none_cases = vec![None; example_count];
    let Some(current_key) = run_key.filter(|key| !key.is_empty()) else {
        return Ok(FrozenBindingResolution {
            binding: candidate.clone(),
            binding_intact: false,
            matched_once_by_example: none_matches,
            strict_by_example: none_strict,
            case_index_by_example: none_cases,
        });
    };
    let path = evidence_dir(root).join("cli-case-binding.json");
    let relative = evidence_relative(root, "cli-case-binding.json");
    let existing = path
        .exists()
        .then(|| std::fs::read(&path).ok())
        .flatten()
        .and_then(|bytes| serde_json::from_slice::<CaseBinding>(&bytes).ok())
        .filter(|frozen| frozen.run_key.as_deref() == Some(current_key));
    if existing.is_none() && prior_check_ran {
        return Ok(FrozenBindingResolution {
            binding: candidate.clone(),
            binding_intact: false,
            matched_once_by_example: none_matches,
            strict_by_example: none_strict,
            case_index_by_example: none_cases,
        });
    }

    let mut matched_once_by_example = vec![false; example_count];
    let mut strict_by_example = vec![false; example_count];
    let mut used = vec![false; example_count];
    let mut pre_pos_for_example: Vec<Option<usize>> = vec![None; example_count];
    let mut cases: Vec<BoundCase> = Vec::new();
    let mut entry = candidate.entry.clone();
    let mut top_launch_form = candidate.launch_form;
    let mut top_console_script = candidate.console_script.clone();
    let mut has_normal = false;

    if let Some(existing) = existing.as_ref() {
        let mut existing_positions = Vec::new();
        let mut frozen_cases = Vec::new();
        for (position, case) in existing.cases.iter().enumerate() {
            if case.id != "invalid" {
                existing_positions.push(position);
                frozen_cases.push(case.clone());
            }
        }
        let mut matched: Vec<Option<usize>> = vec![None; frozen_cases.len()];
        // Pair exact matches first so duplicate commands keep their identity.
        for (frozen_index, frozen_case) in frozen_cases.iter().enumerate() {
            for (example_index, example) in readme.examples.iter().enumerate() {
                if used[example_index] {
                    continue;
                }
                if frozen_case_exact(frozen_case, example, existing) {
                    used[example_index] = true;
                    matched[frozen_index] = Some(example_index);
                    break;
                }
            }
        }
        // Retention matches for the remaining cases and examples.
        for (frozen_index, frozen_case) in frozen_cases.iter().enumerate() {
            if matched[frozen_index].is_some() {
                continue;
            }
            for (example_index, example) in readme.examples.iter().enumerate() {
                if used[example_index] {
                    continue;
                }
                if frozen_case_retained(frozen_case, example, existing) {
                    used[example_index] = true;
                    matched[frozen_index] = Some(example_index);
                    break;
                }
            }
        }
        let intact = matched.iter().all(Option::is_some);
        if !intact {
            let mut case_index_by_example = vec![None; example_count];
            for (frozen_index, example_index) in matched.iter().enumerate() {
                if let Some(example_index) = *example_index {
                    matched_once_by_example[example_index] =
                        frozen_cases[frozen_index].matched_once;
                    strict_by_example[example_index] = frozen_cases[frozen_index].strict;
                    case_index_by_example[example_index] = Some(existing_positions[frozen_index]);
                }
            }
            return Ok(FrozenBindingResolution {
                binding: existing.clone(),
                binding_intact: false,
                matched_once_by_example,
                strict_by_example,
                case_index_by_example,
            });
        }
        entry = existing.entry.clone();
        top_launch_form = existing.launch_form;
        top_console_script = existing.console_script.clone();
        has_normal = existing.cases.iter().any(|case| case.id == "normal");
        for (frozen_index, example_index_opt) in matched.iter().enumerate() {
            let example_index = example_index_opt.expect("intact checked");
            let example = &readme.examples[example_index];
            let mut case = frozen_cases[frozen_index].clone();
            matched_once_by_example[example_index] = case.matched_once;
            activate_frozen_case(
                &mut case,
                example,
                &resolved_location(&example.source, example.line),
            );
            strict_by_example[example_index] = case.strict;
            let pre_pos = cases.len();
            cases.push(case);
            pre_pos_for_example[example_index] = Some(pre_pos);
        }
        if has_normal && entry.is_empty() {
            entry = candidate.entry.clone();
        }
    }

    let mut next_id = 1usize;
    for (example_index, example) in readme.examples.iter().enumerate() {
        if used[example_index] {
            continue;
        }
        let id = unique_example_id(&cases, &mut next_id);
        let case = bound_case_from_example(id, example);
        strict_by_example[example_index] = case.strict;
        let pre_pos = cases.len();
        cases.push(case);
        pre_pos_for_example[example_index] = Some(pre_pos);
    }

    if !has_normal
        && let Some(example_index) =
            readme
                .examples
                .iter()
                .enumerate()
                .find_map(|(index, example)| {
                    (pre_pos_for_example[index].is_some()
                        && !example.p3
                        && example.unreadable.is_none()
                        && example.invocation.is_some())
                    .then_some(index)
                })
    {
        let pre_pos = pre_pos_for_example[example_index].expect("checked present");
        let invocation = readme.examples[example_index]
            .invocation
            .as_ref()
            .expect("checked readable");
        cases[pre_pos].id = "normal".to_string();
        cases[pre_pos].launch_form = Some(invocation.launch_form);
        cases[pre_pos].console_script = invocation.console_script.clone();
        entry = candidate.entry.clone();
        top_launch_form = invocation.launch_form;
        top_console_script = invocation.console_script.clone();
        has_normal = true;
    }

    let normal_pre_pos = if has_normal {
        readme
            .examples
            .iter()
            .enumerate()
            .find_map(|(index, _)| {
                let pre_pos = pre_pos_for_example[index]?;
                (cases[pre_pos].id == "normal").then_some(pre_pos)
            })
            .or_else(|| cases.iter().position(|case| case.id == "normal"))
    } else {
        None
    };
    let old_len = cases.len();
    let mut new_pos_of_old = vec![0usize; old_len];
    let mut ordered = Vec::with_capacity(old_len + 1);
    if let Some(normal_pos) = normal_pre_pos {
        new_pos_of_old[normal_pos] = ordered.len();
        ordered.push(cases[normal_pos].clone());
    }
    ordered.push(invalid_bound_case());
    for old_pos in 0..old_len {
        if Some(old_pos) == normal_pre_pos {
            continue;
        }
        new_pos_of_old[old_pos] = ordered.len();
        ordered.push(cases[old_pos].clone());
    }
    let mut case_index_by_example = vec![None; example_count];
    for (example_index, pre_pos) in pre_pos_for_example.iter().enumerate() {
        if let Some(pre_pos) = *pre_pos {
            case_index_by_example[example_index] = Some(new_pos_of_old[pre_pos]);
        }
    }
    let binding = CaseBinding {
        entry,
        cases: ordered,
        launch_form: top_launch_form,
        console_script: top_console_script,
        run_key: Some(current_key.to_string()),
    };
    let changed = existing.as_ref().is_none_or(|existing| {
        existing.entry != binding.entry
            || existing.cases != binding.cases
            || existing.launch_form != binding.launch_form
            || existing.console_script != binding.console_script
            || existing.run_key != binding.run_key
    });
    if changed {
        write_json(root, &relative, &binding)?;
    }
    Ok(FrozenBindingResolution {
        binding,
        binding_intact: true,
        matched_once_by_example,
        strict_by_example,
        case_index_by_example,
    })
}

#[derive(Debug, Clone)]
struct ExampleDecision {
    result: ExampleResult,
    expected_claim: Vec<String>,
    claim_matched: bool,
    comment_unverified_lines: Vec<usize>,
}

fn decide_example_result(
    example: &ResolvedExample,
    observation: Option<&Observation>,
    matched_once: bool,
    frozen_strict: bool,
) -> ExampleDecision {
    let mut result = example.result;
    let mut decision = ExampleDecision {
        result,
        expected_claim: Vec::new(),
        claim_matched: false,
        comment_unverified_lines: Vec::new(),
    };
    if example.p3 {
        decision.result = ExampleResult::P3Line;
        return decision;
    }
    if example.unreadable.is_some() || example.invocation.is_none() {
        decision.result = if example.expected.is_empty()
            && example.comments.is_empty()
            && !example.output_context
            && example.unowned_lines.is_empty()
        {
            result = ExampleResult::UsageOnly;
            result
        } else {
            result = ExampleResult::NotVerified;
            result
        };
        return decision;
    }
    let Some(observation) = observation else {
        decision.result = if example.expected.is_empty()
            && example.comments.is_empty()
            && !example.output_context
            && !example.from_output_region
            && example.unowned_lines.is_empty()
        {
            result = ExampleResult::UsageOnly;
            result
        } else {
            result = ExampleResult::NotVerified;
            result
        };
        return decision;
    };
    let stdout_lines = observation
        .stdout
        .text
        .lines()
        .map(|line| line.trim_end().to_string())
        .collect::<Vec<_>>();
    let mut expected = example.expected.clone();
    for comment in &example.comments {
        if observation.exit_code == Some(0) && stdout_lines.iter().any(|line| line == &comment.body)
        {
            expected.push(comment.body.clone());
        } else {
            decision.comment_unverified_lines.push(comment.line);
        }
    }
    let exit_ok = observation.exit_code == Some(0);
    let matched = exit_ok
        && expected
            .iter()
            .all(|claim| stdout_lines.iter().any(|line| line == claim));
    decision.expected_claim = expected.clone();
    decision.claim_matched = !expected.is_empty() && matched;
    let has_unowned = !example.unowned_lines.is_empty();
    decision.result = if expected.is_empty() {
        if !decision.comment_unverified_lines.is_empty() || !exit_ok || has_unowned {
            result = ExampleResult::NotVerified;
            result
        } else {
            result = ExampleResult::UsageOnly;
            result
        }
    } else if has_unowned {
        result = ExampleResult::NotVerified;
        result
    } else if matched && decision.comment_unverified_lines.is_empty() {
        result = ExampleResult::Matched;
        result
    } else if matched {
        result = ExampleResult::NotVerified;
        result
    } else if example.strict || frozen_strict || matched_once {
        result = ExampleResult::Mismatched;
        result
    } else {
        result = ExampleResult::NotVerified;
        result
    };
    decision
}

#[derive(Debug, Default)]
struct ResolvedSummary {
    unverified_lines: Vec<String>,
    unverified_output_lines: Vec<String>,
    unverified_usage_only_lines: Vec<String>,
    fence_unverified_lines: Vec<String>,
    read_as_command_lines: Vec<String>,
}

impl ResolvedSummary {
    fn sort_dedup(&mut self) {
        self.unverified_lines.sort_unstable();
        self.unverified_lines.dedup();
        self.unverified_output_lines.sort_unstable();
        self.unverified_output_lines.dedup();
        self.unverified_usage_only_lines.sort_unstable();
        self.unverified_usage_only_lines.dedup();
        self.fence_unverified_lines.sort_unstable();
        self.fence_unverified_lines.dedup();
        self.read_as_command_lines.sort_unstable();
        self.read_as_command_lines.dedup();
    }
}

fn summarize_without_observations(
    readme: &ResolvedReadme,
    strict_by_example: &[bool],
) -> ResolvedSummary {
    let mut summary = ResolvedSummary::default();
    for (index, example) in readme.examples.iter().enumerate() {
        let location = resolved_location(&example.source, example.line);
        if example.from_output_region {
            summary.read_as_command_lines.push(location.clone());
        }
        let decision = decide_example_result(
            example,
            None,
            false,
            strict_by_example.get(index).copied().unwrap_or(false),
        );
        match decision.result {
            ExampleResult::P3Line => summary.unverified_lines.push(location),
            ExampleResult::UsageOnly => {
                if example.unreadable.is_some() {
                    summary.unverified_usage_only_lines.push(location);
                }
            }
            ExampleResult::NotVerified => {
                for unowned in &example.unowned_lines {
                    summary.unverified_lines.push(unowned.clone());
                    summary.unverified_output_lines.push(unowned.clone());
                }
                if example.shell_next_fence {
                    summary.fence_unverified_lines.push(
                        example
                            .fence_location
                            .clone()
                            .unwrap_or_else(|| location.clone()),
                    );
                } else if example.unreadable.is_some()
                    || example.output_context
                    || !example.expected.is_empty()
                    || example.from_output_region
                    || example.invocation.is_none()
                {
                    summary.unverified_output_lines.push(location);
                }
                for comment_line in &decision.comment_unverified_lines {
                    summary
                        .unverified_output_lines
                        .push(resolved_location(&example.source, *comment_line));
                }
            }
            ExampleResult::Matched | ExampleResult::Mismatched => {}
        }
    }
    summary.sort_dedup();
    summary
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
        .filter(|(_, example)| {
            !example.p3 && example.unreadable.is_none() && example.invocation.is_some()
        })
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    let normal_index = readable_indices.first().copied();
    if config.freeze_binding && config.run_key.as_deref().is_none_or(str::is_empty) {
        let summary = summarize_without_observations(&readme, &[]);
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
            unverified_lines: summary.unverified_lines,
            resolved_unverified_output_lines: summary.unverified_output_lines,
            resolved_unverified_usage_only_lines: summary.unverified_usage_only_lines,
            resolved_heading_lines: readme.headings.clone(),
            resolved_fence_unverified_lines: summary.fence_unverified_lines,
            resolved_read_as_command_lines: summary.read_as_command_lines,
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
    let resolution = if config.freeze_binding {
        freeze_resolved_binding(
            root,
            &candidate,
            &readme,
            config.run_key.as_deref(),
            config.prior_check_ran,
        )?
    } else {
        FrozenBindingResolution {
            binding: candidate,
            binding_intact: true,
            matched_once_by_example: vec![false; readme.examples.len()],
            strict_by_example: readme.examples.iter().map(|e| e.strict).collect(),
            case_index_by_example: vec![None; readme.examples.len()],
        }
    };
    let binding = resolution.binding;
    let binding_intact = resolution.binding_intact;
    let matched_once_by_example = resolution.matched_once_by_example;
    let strict_by_example = resolution.strict_by_example;
    let case_index_by_example = resolution.case_index_by_example;
    let Some(normal_index) = normal_index else {
        let summary = summarize_without_observations(&readme, &strict_by_example);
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
            unverified_lines: summary.unverified_lines,
            resolved_unverified_output_lines: summary.unverified_output_lines,
            resolved_unverified_usage_only_lines: summary.unverified_usage_only_lines,
            resolved_heading_lines: readme.headings.clone(),
            resolved_fence_unverified_lines: summary.fence_unverified_lines,
            resolved_read_as_command_lines: summary.read_as_command_lines,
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
    let mut summary = ResolvedSummary::default();
    let mut output_claims = Vec::new();
    let mut matched_examples = vec![false; readme.examples.len()];
    for (index, example) in readme.examples.iter().enumerate() {
        let location = resolved_location(&example.source, example.line);
        if example.from_output_region {
            summary.read_as_command_lines.push(location.clone());
        }
        let matched_once = matched_once_by_example.get(index).copied().unwrap_or(false);
        let frozen_strict = strict_by_example.get(index).copied().unwrap_or(false);
        let needs_observe = !example.p3
            && example.unreadable.is_none()
            && example.invocation.is_some()
            && (!example.expected.is_empty()
                || !example.comments.is_empty()
                || example.from_output_region);
        let observation = if needs_observe {
            if index == normal_index && !observations.is_empty() {
                Some(observations[0].clone())
            } else {
                let invocation = example
                    .invocation
                    .as_ref()
                    .expect("readable example invocation");
                Some(observe_invocation(
                    root,
                    invocation,
                    &example.args,
                    example.stdin.as_deref(),
                    config.timeout,
                    &format!("output-claim-{}", index + 1),
                )?)
            }
        } else {
            None
        };
        let decision =
            decide_example_result(example, observation.as_ref(), matched_once, frozen_strict);
        match decision.result {
            ExampleResult::P3Line => {
                summary.unverified_lines.push(location);
            }
            ExampleResult::UsageOnly => {
                if example.unreadable.is_some() {
                    summary.unverified_usage_only_lines.push(location);
                }
            }
            ExampleResult::Matched | ExampleResult::Mismatched => {
                let matched = decision.result == ExampleResult::Matched;
                if matched {
                    matched_examples[index] = true;
                }
                let nearest_miss = (!matched)
                    .then(|| observation.as_ref().map(|obs| obs.stdout.text.clone()))
                    .flatten();
                output_claims.push(OutputClaimBinding {
                    claim: decision.expected_claim.join("\n"),
                    matched,
                    nearest_miss,
                    source: Some(location),
                    observation,
                });
            }
            ExampleResult::NotVerified => {
                for unowned in &example.unowned_lines {
                    summary.unverified_lines.push(unowned.clone());
                    summary.unverified_output_lines.push(unowned.clone());
                }
                if !decision.expected_claim.is_empty() && decision.claim_matched {
                    matched_examples[index] = true;
                    output_claims.push(OutputClaimBinding {
                        claim: decision.expected_claim.join("\n"),
                        matched: true,
                        nearest_miss: None,
                        source: Some(location.clone()),
                        observation,
                    });
                }
                if example.shell_next_fence && !decision.claim_matched {
                    summary.fence_unverified_lines.push(
                        example
                            .fence_location
                            .clone()
                            .unwrap_or_else(|| location.clone()),
                    );
                } else if !example.p3 {
                    let add_example_line = example.unreadable.is_some()
                        || example.output_context
                        || (!decision.claim_matched
                            && !example.expected.is_empty()
                            && !example.shell_next_fence)
                        || (decision.expected_claim.is_empty()
                            && decision.comment_unverified_lines.is_empty()
                            && example.invocation.is_some());
                    if add_example_line {
                        summary.unverified_output_lines.push(location);
                    }
                }
                for comment_line in &decision.comment_unverified_lines {
                    summary
                        .unverified_output_lines
                        .push(resolved_location(&example.source, *comment_line));
                }
            }
        }
    }
    summary.sort_dedup();
    let mut binding = binding;
    if config.freeze_binding
        && binding_intact
        && config.run_key.as_deref().is_some_and(|key| !key.is_empty())
    {
        let mut changed = false;
        for (index, matched) in matched_examples.iter().enumerate() {
            if *matched
                && let Some(case_index) = case_index_by_example[index]
                && !binding.cases[case_index].matched_once
            {
                binding.cases[case_index].matched_once = true;
                changed = true;
            }
            if let Some(case_index) = case_index_by_example[index] {
                let strict = readme.examples[index].strict
                    || strict_by_example.get(index).copied().unwrap_or(false);
                if strict && !binding.cases[case_index].strict {
                    binding.cases[case_index].strict = true;
                    changed = true;
                }
            }
        }
        if changed {
            write_json(
                root,
                &evidence_relative(root, "cli-case-binding.json"),
                &binding,
            )?;
        }
    }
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
    let ok = failure_kinds.is_empty()
        && !claims_failed
        && summary.unverified_output_lines.is_empty()
        && summary.fence_unverified_lines.is_empty();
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
        unverified_lines: summary.unverified_lines,
        resolved_unverified_output_lines: summary.unverified_output_lines,
        resolved_unverified_usage_only_lines: summary.unverified_usage_only_lines,
        resolved_heading_lines: readme.headings.clone(),
        resolved_fence_unverified_lines: summary.fence_unverified_lines,
        resolved_read_as_command_lines: summary.read_as_command_lines,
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
            let recorded = report
                .resolved_unverified_usage_only_lines
                .contains(&"README.md:9".to_string())
                || report.unverified_lines.contains(&"README.md:9".to_string());
            assert!(recorded, "{shape}: {report:?}");
            let case = report
                .binding
                .cases
                .iter()
                .find(|case| case.source == "README.md:9")
                .unwrap_or_else(|| panic!("{shape}: missing case in {report:?}"));
            assert!(case.unreadable.is_some(), "{shape}: {case:?}");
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
    fn dollar_fence_lines_are_output_and_no_dollar_unreadable_line_has_output_example() {
        let dir = workspace(
            "# app\n\n```console\n$ python3 src/app/main.py a b\ncount=2\nuv run app x\n```\n",
            COUNT_SCRIPT,
        );
        let report = run_report(dir.path());
        assert_eq!(report.output_claims.len(), 1, "{report:?}");
        assert!(!report.output_claims[0].matched, "{report:?}");
        assert_eq!(report.output_claims[0].claim, "count=2\nuv run app x");

        let dir = workspace(
            "# app\n\n```console\npython3 src/app/main.py a b\ncount=2\nuv run app x\n```\n",
            COUNT_SCRIPT,
        );
        let report = run_report(dir.path());
        assert_eq!(report.output_claims.len(), 1, "{report:?}");
        assert!(report.output_claims[0].matched, "{report:?}");
        assert!(
            report
                .resolved_unverified_output_lines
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
        // src-layout only (P-1): the next shell-named fence after a usage-only
        // example calls nothing of this project and does not match, so it is
        // Partial instead of silently dropped. Legacy cli/main.py is unchanged.
        assert!(!report.ok, "{report:?}");
        assert_eq!(report.output_claims.len(), 1);
        assert!(report.output_claims[0].matched);
    }

    #[test]
    fn unlabeled_output_fence_mismatch_is_unverified_but_labeled_mismatch_fails() {
        let dir = workspace(
            "# app\n\n```console\npython3 src/app/main.py a b\n```\n\n```text\nwrong\n```\n",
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
            "# app\n\n```console\n$ python3 src/app/main.py a b\n```\n\n```text\nwrong\n```\n",
            COUNT_SCRIPT,
        );
        let report = run_report(dir.path());
        // src-layout only (PM b2): a separate unlabeled next fence that does not
        // match is Partial even when the command fence has `$ `; a labeled next
        // fence or same-fence `$ ` wrong output stays Failed.
        assert!(report.output_claims.is_empty(), "{report:?}");
        assert_eq!(
            report.resolved_unverified_output_lines,
            vec!["README.md:4".to_string()],
            "{report:?}"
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
            "# app\n\n```console\npython3 src/app/main.py a b\n```\n\n```text\ncount=2\n```\n",
            COUNT_SCRIPT,
        );
        let first = run(dir.path(), config(Some("run_start:1:0"), true, "")).unwrap();
        assert!(first.ok, "{first:?}");
        std::fs::write(
            dir.path().join("src/app/main.py"),
            "import argparse\np=argparse.ArgumentParser()\np.add_argument('items', nargs='*')\np.parse_args()\nprint('count=3')\n",
        )
        .unwrap();
        for attempt in 0..2 {
            let report = run(dir.path(), config(Some("run_start:1:0"), true, "")).unwrap();
            assert_eq!(
                report.output_claims.len(),
                1,
                "attempt {attempt}: {report:?}"
            );
            assert!(
                !report.output_claims[0].matched,
                "attempt {attempt}: {report:?}"
            );
            assert!(report.resolved_unverified_output_lines.is_empty());
        }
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

    const HELLO_SCRIPT: &str = r#"import argparse
import sys

parser = argparse.ArgumentParser(prog="app")
parser.add_argument("items", nargs="*")
args = parser.parse_args()
data = " ".join(args.items).strip() or sys.stdin.read().strip()
print(f"Hello from app {data}")
"#;

    #[test]
    fn wrong_inline_outputs_in_q_dollar_fence_fail() {
        for wrong in [
            "Hello from app",
            "saved to out/app now WRONG",
            "Hello (app) x",
            "[INFO] app started",
        ] {
            let readme =
                format!("# app\n\n```console\n$ python3 src/app/main.py hello\n{wrong}\n```\n");
            let dir = workspace(&readme, HELLO_SCRIPT);
            let report = run_report(dir.path());
            assert!(!report.ok, "{wrong}: {report:?}");
            assert_eq!(report.output_claims.len(), 1, "{wrong}: {report:?}");
            assert!(!report.output_claims[0].matched, "{wrong}: {report:?}");
            assert_eq!(report.output_claims[0].claim, wrong, "{report:?}");
            assert!(report.resolved_unverified_output_lines.is_empty());
        }
        let dir = workspace(
            "# app\n\n```console\n$ python3 src/app/main.py hello\nHello from app hello\n```\n",
            HELLO_SCRIPT,
        );
        let report = run_report(dir.path());
        assert!(report.ok, "{report:?}");
        assert_eq!(report.output_claims.len(), 1);
        assert!(report.output_claims[0].matched);
    }

    #[test]
    fn c4_unreadable_forms_are_recorded_not_dropped() {
        for shape in [
            ".venv/bin/app x",
            "app.exe x",
            "python3 $PWD/src/app/main.py x",
            "/tmp/work/src/app/main.py x",
            "$(app x)",
            "echo $(app x)",
            "out=$(app x)",
            "`app x`",
            "(app x)",
            "app&&app x",
            "[ -f a ] && app x",
        ] {
            let readme = format!(
                "# app\n\n```console\n$ python3 src/app/main.py a b\ncount=2\n```\n\n```console\n{shape}\n```\n"
            );
            let dir = workspace(&readme, COUNT_SCRIPT);
            let report = run_report(dir.path());
            let recorded = report
                .resolved_unverified_usage_only_lines
                .contains(&"README.md:9".to_string())
                || report.unverified_lines.contains(&"README.md:9".to_string());
            assert!(recorded, "{shape}: {report:?}");
            let case = report
                .binding
                .cases
                .iter()
                .find(|case| case.source == "README.md:9")
                .unwrap_or_else(|| panic!("{shape}: missing case: {report:?}"));
            assert!(case.unreadable.is_some(), "{shape}: {case:?}");
            assert!(report.ok, "{shape}: {report:?}");
        }
    }

    #[test]
    fn c4_argument_path_lines_are_unverified_lines_and_keep_full() {
        let readme = "# app\n\n```console\n$ python3 src/app/main.py hello\nHello from app hello\n```\n\n```console\n$ git clone https://github.com/me/app\nCloning...\n```\n\n```console\n$ ls src/app\nsrc/app/main.py\n```\n\n```console\nmkdir -p src/app\ncd src/app\n```\n\n```text\n├── src/app\n```\n";
        let dir = workspace(readme, HELLO_SCRIPT);
        let report = run_report(dir.path());
        assert!(report.ok, "{report:?}");
        assert_eq!(report.output_claims.len(), 1);
        assert!(report.output_claims[0].matched);
        assert!(
            report
                .unverified_lines
                .contains(&"README.md:19".to_string()),
            "{report:?}"
        );
        for line in [9, 14, 19, 20, 24] {
            let loc = format!("README.md:{line}");
            assert!(report.unverified_lines.contains(&loc), "{loc}: {report:?}");
        }
    }

    #[test]
    fn s1_no_dollar_ambiguous_lines_are_unverified_not_full() {
        let dir = workspace(
            "# app\n\n```console\npython3 src/app/main.py hello\nHello from app hello\nHello from app\n```\n",
            HELLO_SCRIPT,
        );
        let report = run_report(dir.path());
        assert!(!report.ok, "{report:?}");
        assert!(
            report
                .resolved_unverified_output_lines
                .contains(&"README.md:5".to_string()),
            "{report:?}"
        );

        let dir = workspace(
            "# app\n\n```console\n$ python3 src/app/main.py hello\n```\n\n```text\nHello from app\n```\n",
            HELLO_SCRIPT,
        );
        let report = run_report(dir.path());
        assert!(!report.ok, "{report:?}");
        assert!(
            report
                .resolved_unverified_output_lines
                .contains(&"README.md:4".to_string()),
            "{report:?}"
        );

        let dir = workspace(
            "# app\n\n```console\npip install .\npython3 src/app/main.py hello\npytest\n```\n",
            HELLO_SCRIPT,
        );
        let report = run_report(dir.path());
        assert!(!report.ok, "{report:?}");
        assert!(report.output_claims.is_empty(), "{report:?}");
    }

    #[test]
    fn numbered_list_fence_indentation_is_stripped_but_output_indent_kept() {
        let readme = "# app\n\n1. Run:\n\n   ```console\n   $ python3 src/app/main.py hello\n   Hello from app hello\n   ```\n";
        let dir = workspace(readme, HELLO_SCRIPT);
        let report = run_report(dir.path());
        assert!(report.ok, "{report:?}");
        assert_eq!(report.output_claims.len(), 1);
        assert!(report.output_claims[0].matched);

        let indented_script = HELLO_SCRIPT.replace(
            "print(f\"Hello from app {data}\")",
            "print(f\"  Hello from app {data}\")",
        );
        let readme = "# app\n\n1. Run:\n\n   ```console\n   $ python3 src/app/main.py hello\n     Hello from app hello\n   ```\n";
        let dir = workspace(readme, &indented_script);
        let report = run_report(dir.path());
        assert!(report.ok, "{report:?}");
        assert!(report.output_claims[0].matched);
    }

    #[test]
    fn p4_toml_and_clone_cd_pip_shapes_stay_partial() {
        let dir = workspace("# app\n\n```toml\nname = \"app\"\n```\n", HELLO_SCRIPT);
        let report = run_report(dir.path());
        assert!(!report.ok, "{report:?}");
        assert!(
            report
                .resolved_unverified_usage_only_lines
                .contains(&"README.md:4".to_string()),
            "{report:?}"
        );

        let dir = workspace(
            "# app\n\n```bash\ngit clone https://github.com/me/app\ncd app\npip install .\n```\n",
            HELLO_SCRIPT,
        );
        let report = run_report(dir.path());
        assert!(!report.ok, "{report:?}");
        assert!(
            report.unverified_lines.contains(&"README.md:4".to_string()),
            "{report:?}"
        );
        let cd_case = report
            .binding
            .cases
            .iter()
            .find(|case| case.raw.as_deref() == Some("cd app"))
            .unwrap_or_else(|| panic!("missing cd app case: {report:?}"));
        assert!(cd_case.unreadable.is_some(), "{cd_case:?}");
        assert_eq!(cd_case.source, "README.md:5");
    }

    #[test]
    fn s1_argument_path_output_after_unlabeled_command_marks_previous_not_verified() {
        let readme = "# app\n\n```console\n$ python3 src/app/main.py hello\nHello from app hello\n```\n\n```console\npython3 src/app/main.py world\n```\n\n```text\nsaved to out/app now WRONG\n```\n";
        let dir = workspace(readme, HELLO_SCRIPT);
        let report = run_report(dir.path());
        assert!(!report.ok, "{report:?}");
        assert_eq!(report.output_claims.len(), 1, "{report:?}");
        assert!(report.output_claims[0].matched, "{report:?}");
        assert!(
            report
                .resolved_unverified_output_lines
                .contains(&"README.md:9".to_string()),
            "{report:?}"
        );
    }

    fn reader_would_be_full(report: &Report) -> bool {
        report.ok
            && report.failure_kinds.is_empty()
            && report.binding_intact
            && report.c1_ok
            && report.c4_ok
            && !report.output_claims.is_empty()
            && report.output_claims.iter().all(|claim| claim.matched)
            && report.resolved_unverified_output_lines.is_empty()
            && report.resolved_fence_unverified_lines.is_empty()
    }

    fn reader_failed(report: &Report) -> bool {
        !report.binding_intact
            || !report.c1_ok
            || !report.c4_ok
            || report
                .failure_kinds
                .iter()
                .any(|kind| kind != "cli_output_claims:observed_stdout_mismatch")
            || report.output_claims.iter().any(|claim| !claim.matched)
    }

    fn fresh_report(readme: &str, script: &str) -> Report {
        let dir = workspace(readme, script);
        run_report(dir.path())
    }

    #[test]
    fn r1_wrong_output_shapes_are_never_full() {
        let base =
            "# app\n\n```console\n$ python3 src/app/main.py hello\nHello from app hello\n```\n";
        for spelling in [
            "py src/app/main.py hello",
            "uv run src/app/main.py hello",
            "pypy3 src/app/main.py hello",
            "time src/app/main.py hello",
            "sudo ./src/app/main.py hello",
        ] {
            let readme = format!("{base}\n```console\n{spelling}\nHello WRONG\n```\n");
            let report = fresh_report(&readme, HELLO_SCRIPT);
            assert!(
                !reader_would_be_full(&report) && !report.ok,
                "{spelling}: {report:?}"
            );
        }

        let readme = format!("{base}\n```console\nbash -c 'app hello'\nHello WRONG\n```\n");
        let report = fresh_report(&readme, HELLO_SCRIPT);
        assert!(!reader_would_be_full(&report) && !report.ok, "{report:?}");

        let readme =
            "# app\n\n```console\npython3 src/app/main.py hello\nsaved to out/app now WRONG\n```\n";
        let report = fresh_report(readme, HELLO_SCRIPT);
        assert!(!reader_would_be_full(&report) && !report.ok, "{report:?}");
        assert!(
            report
                .resolved_unverified_output_lines
                .contains(&"README.md:4".to_string()),
            "{report:?}"
        );

        for next_output in [
            "a | b",
            "python3 somewhere else",
            "printf x",
            "echo x",
            "cat x",
            "pip x",
        ] {
            let readme = format!(
                "{base}\n```console\n$ python3 src/app/main.py hello\n```\n\n```text\n{next_output}\n```\n"
            );
            let report = fresh_report(&readme, HELLO_SCRIPT);
            assert!(
                !reader_would_be_full(&report) && !report.ok,
                "{next_output}: {report:?}"
            );
        }

        let readme = format!(
            "{base}\n```console\n$ pip install .\npython3 src/app/main.py zzz\nHello WRONG\n```\n"
        );
        let report = fresh_report(&readme, HELLO_SCRIPT);
        assert!(!reader_would_be_full(&report) && !report.ok, "{report:?}");

        // R1 f: next fence and Output: placements must not be Full.
        for case in ["```text\napp wrote 3\n```", "```console\napp wrote 3\n```"] {
            let readme = format!(
                "{base}\n```console\n$ python3 src/app/main.py hello\n```\n\n{case}\n\n{base}"
            );
            let report = fresh_report(&readme, HELLO_SCRIPT);
            assert!(!reader_would_be_full(&report), "{case}: {report:?}");
        }
        let readme = format!(
            "{base}\n```console\n$ python3 src/app/main.py hello\n```\n\nOutput:\n\n```text\napp wrote 3\n```\n\n{base}"
        );
        let report = fresh_report(&readme, HELLO_SCRIPT);
        assert!(!reader_would_be_full(&report), "{report:?}");
    }

    #[test]
    fn b1_unreadable_shapes_with_wrong_output_in_five_placements_are_never_full() {
        let base =
            "# app\n\n```console\n$ python3 src/app/main.py hello\nHello from app hello\n```\n";
        let shapes = [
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
        ];
        for shape in shapes {
            let cases = [
                format!("```console\n{shape}\nHello WRONG\n```\n"),
                format!("```console\n{shape}\n```\n\n```text\nHello WRONG\n```\n"),
                format!("```console\n{shape}\n```\n\nOutput:\n\n```text\nHello WRONG\n```\n"),
                format!("```console\n$ {shape}\nHello WRONG\n```\n"),
                format!("```console\n{shape}\nHello WRONG\n"),
            ];
            for (placement, case) in cases.iter().enumerate() {
                let readme = format!("{base}\n{case}");
                let report = fresh_report(&readme, HELLO_SCRIPT);
                assert!(
                    !reader_would_be_full(&report) && !report.ok,
                    "{shape} placement {placement}: {report:?}"
                );
            }
        }
    }

    #[test]
    fn b2_and_p2_reader_rules() {
        for content in [
            "pytest",
            "src/app/main.py\nREADME.md",
            "{\"name\": \"app\"}",
        ] {
            let readme = format!(
                "# app\n\n```console\n$ python3 src/app/main.py a b\n```\n\n```text\n{content}\n```\n"
            );
            let report = fresh_report(&readme, COUNT_SCRIPT);
            assert!(!report.ok, "{content}: {report:?}");
            assert!(!reader_failed(&report), "{content}: {report:?}");
        }
        let readme =
            "# app\n\n```console\n$ python3 src/app/main.py a b\n```\n\n```text\ncount=2\n```\n";
        let report = fresh_report(readme, COUNT_SCRIPT);
        assert!(reader_would_be_full(&report), "{report:?}");

        const QUIET_SCRIPT: &str = r#"import argparse

def main():
    parser = argparse.ArgumentParser(prog="app")
    parser.add_argument("items", nargs="*")
    parser.parse_args()
    return 0

if __name__ == "__main__":
    raise SystemExit(main())
"#;
        let readme = "# app\n\n```console\npython3 src/app/main.py hello\napp wrote 3\n```\n";
        let report = fresh_report(readme, QUIET_SCRIPT);
        // P-2 literal (PM approved): an output-region example with exit 0 and
        // no output lines is usage_only and keeps the `read as a command`
        // display; non-zero exit is not verified.
        assert!(report.ok, "{report:?}");
        assert!(
            report
                .resolved_read_as_command_lines
                .contains(&"README.md:5".to_string()),
            "{report:?}"
        );
        let readme =
            "# app\n\n```console\npython3 src/app/main.py hello\napp wrote 3\nnot a command\n```\n";
        let report = fresh_report(readme, QUIET_SCRIPT);
        assert!(!reader_would_be_full(&report) && !report.ok, "{report:?}");
        assert!(
            report
                .resolved_unverified_output_lines
                .contains(&"README.md:5".to_string()),
            "{report:?}"
        );
    }

    const COMBO_SCRIPT: &str = r#"import argparse
import sys

def main():
    parser = argparse.ArgumentParser(prog="app")
    parser.add_argument("items", nargs="*")
    args = parser.parse_args()
    data = " ".join(args.items).strip() or sys.stdin.read().strip()
    print(f"Hello from app {data}")
    return 0

if __name__ == "__main__":
    raise SystemExit(main())
"#;

    fn combo_readme(
        spelling: &str,
        prompt: bool,
        info: &str,
        placement: usize,
        position: usize,
        output: &str,
    ) -> String {
        let command = if prompt {
            format!("$ {spelling}")
        } else {
            spelling.to_string()
        };
        let fence = format!("```{info}");
        let case = match placement {
            0 => format!("{fence}\n{command}\n{output}\n```\n"),
            1 => format!("{fence}\n{command}\n```\n\n```text\n{output}\n```\n"),
            2 => format!("{fence}\n{command}\n```\n\nOutput:\n\n```text\n{output}\n```\n"),
            _ => format!("{fence}\n{command}\n{output}\n"),
        };
        let base =
            "# app\n\n```console\n$ python3 src/app/main.py hello\nHello from app hello\n```\n";
        match position {
            0 => format!("# app\n\n{case}"),
            1 => format!("{base}\n{case}"),
            _ => format!("{case}\n\n{base}"),
        }
    }

    #[test]
    fn rev4_combinatorial_reader_no_wrong_full_no_readable_correct_failed() {
        let spellings = [
            "python3 src/app/main.py hello",
            "py src/app/main.py hello",
            "bash -c 'app hello'",
            ".venv/bin/app hello",
            "app hello",
        ];
        let infos = ["console", "bash", "text", "json", ""];
        let total = spellings.len() * 2 * infos.len() * 4 * 3;
        let mut state: u64 = 0x1616_0004;
        let mut next = || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 33) as usize
        };
        let mut selected = Vec::new();
        while selected.len() < 30 {
            let value = next() % total;
            if !selected.contains(&value) {
                selected.push(value);
            }
        }
        for value in selected {
            let mut rem = value;
            let position = rem % 3;
            rem /= 3;
            let placement = rem % 4;
            rem /= 4;
            let info = infos[rem % infos.len()];
            rem /= infos.len();
            let prompt = rem % 2 == 1;
            rem /= 2;
            let spelling = spellings[rem % spellings.len()];
            let command = if prompt {
                format!("$ {spelling}")
            } else {
                spelling.to_string()
            };
            let effective_position = if placement == 3 && position == 2 {
                1
            } else {
                position
            };
            let wrong = combo_readme(
                spelling,
                prompt,
                info,
                placement,
                effective_position,
                "Hello WRONG",
            );
            let report = fresh_report(&wrong, COMBO_SCRIPT);
            assert!(
                !reader_would_be_full(&report),
                "wrong value={value} spelling={spelling} prompt={prompt} info={info} placement={placement} position={position}: {report:?}"
            );
            let correct = combo_readme(
                spelling,
                prompt,
                info,
                placement,
                effective_position,
                "Hello from app hello",
            );
            let report = fresh_report(&correct, COMBO_SCRIPT);
            let readable = report.binding.cases.iter().any(|case| {
                case.raw.as_deref() == Some(command.as_str())
                    && case.launch_form.is_some()
                    && case.unreadable.is_none()
            });
            if readable {
                assert!(
                    !reader_failed(&report),
                    "correct value={value} spelling={spelling} prompt={prompt} info={info} placement={placement} position={position}: {report:?}"
                );
            }
        }

        // S1: blank lines inside a `$ ` fence are still output.
        let row_script = "import argparse\np=argparse.ArgumentParser(prog=\"app\")\np.add_argument(\"items\", nargs=\"*\")\np.parse_args()\nprint(\"Title\\n\\nrow a\")\n";
        let readme =
            "# app\n\n```console\n$ python3 src/app/main.py hello\nTitle\n\nrow WRONG\n```\n";
        let report = fresh_report(readme, row_script);
        assert!(!reader_would_be_full(&report) && !report.ok, "{report:?}");
        let readme = "# app\n\n```console\n$ python3 src/app/main.py hello\nTitle\n\nrow a\n```\n";
        let report = fresh_report(readme, row_script);
        assert!(reader_would_be_full(&report), "{report:?}");

        // S2: two command lines in a bash fence stay two examples.
        let bash_script = "import argparse\np=argparse.ArgumentParser(prog=\"app\")\np.add_argument(\"items\", nargs=\"*\")\np.parse_args()\nprint(\"x\")\n";
        let readme =
            "# app\n\n```bash\npython3 src/app/main.py a\nx\npython3 src/app/main.py b\nx\n```\n";
        let report = fresh_report(readme, bash_script);
        assert_eq!(report.output_claims.len(), 2, "{report:?}");
        assert!(report.output_claims.iter().all(|claim| claim.matched));
        assert!(reader_would_be_full(&report), "{report:?}");
        let readme =
            "# app\n\n```bash\npython3 src/app/main.py a\nx\npython3 src/app/main.py b\ny\n```\n";
        let report = fresh_report(readme, bash_script);
        assert!(!reader_would_be_full(&report) && !report.ok, "{report:?}");

        // S3: under another command, 2+ words entry/module or start name is
        // not verified; a mere name mention is an unverified line (P3).
        let base =
            "# app\n\n```console\n$ python3 src/app/main.py hello\nHello from app hello\n```\n";
        let readme = format!(
            "{base}\n```console\n$ pip install .\nBuilding wheels for collected packages: app\n```\n"
        );
        let report = fresh_report(&readme, HELLO_SCRIPT);
        assert!(report.ok, "{report:?}");
        assert!(
            report
                .unverified_lines
                .contains(&"README.md:10".to_string()),
            "{report:?}"
        );
        let readme = format!(
            "{base}\n```console\n$ pip install .\npython3 src/app/main.py zzz\nHello WRONG\n```\n"
        );
        let report = fresh_report(&readme, HELLO_SCRIPT);
        assert!(!reader_would_be_full(&report) && !report.ok, "{report:?}");
        let readme = format!("{base}\n```console\n$ ls src/app\nsrc/app/main.py\n```\n");
        let report = fresh_report(&readme, HELLO_SCRIPT);
        assert!(report.ok, "{report:?}");
        assert!(
            report
                .unverified_lines
                .contains(&"README.md:10".to_string()),
            "{report:?}"
        );

        // S4: one-word lines in non-shell fences are not invocations; in shell
        // fences a one-word entry/name with wrong output is not Full.
        let readme = format!("{base}\n```text\nsrc/app/main.py\nREADME.md\n```\n");
        let report = fresh_report(&readme, HELLO_SCRIPT);
        assert!(reader_would_be_full(&report), "{report:?}");
        for one_word in ["./src/app/main.py", ".venv/bin/app"] {
            let readme = format!("{base}\n```console\n{one_word}\nHello WRONG\n```\n");
            let report = fresh_report(&readme, HELLO_SCRIPT);
            assert!(
                !reader_would_be_full(&report) && !report.ok,
                "{one_word}: {report:?}"
            );
        }

        // S5: shell next fence with no project call matches or is Partial;
        // fence after Output: is always output even with a bash info string.
        let count = "import argparse\np=argparse.ArgumentParser()\np.add_argument('items', nargs='*')\np.parse_args()\nprint('count=2')\n";
        let readme =
            "# app\n\n```console\n$ python3 src/app/main.py a b\n```\n\n```bash\ncount=2\n```\n";
        let report = fresh_report(readme, count);
        assert!(reader_would_be_full(&report), "{report:?}");
        let readme =
            "# app\n\n```console\n$ python3 src/app/main.py a b\n```\n\n```bash\ncount=9\n```\n";
        let report = fresh_report(readme, count);
        assert!(!reader_would_be_full(&report) && !report.ok, "{report:?}");
        assert!(
            !report.resolved_fence_unverified_lines.is_empty(),
            "{report:?}"
        );
        let readme = "# app\n\n```console\n$ python3 src/app/main.py a b\n```\n\nOutput:\n\n```bash\ncount=2\n```\n";
        let report = fresh_report(readme, count);
        assert!(reader_would_be_full(&report), "{report:?}");
        let readme = "# app\n\n```console\n$ python3 src/app/main.py a b\n```\n\nOutput:\n\n```bash\ncount=9\n```\n";
        let report = fresh_report(readme, count);
        assert!(!reader_would_be_full(&report) && !report.ok, "{report:?}");

        // Freeze: removing Output: must not lower Failed to Partial; removing
        // an added line or a wrong line added in run 2 ends Failed.
        let dir = workspace(
            "# app\n\n```console\n$ python3 src/app/main.py hello\n```\n",
            HELLO_SCRIPT,
        );
        let key = "run_start:1:0";
        let _ = run(dir.path(), config(Some(key), true, "")).unwrap();
        let labeled = "# app\n\n```console\n$ python3 src/app/main.py hello\n```\n\nOutput:\n\n```text\nHello WRONG\n```\n";
        std::fs::write(dir.path().join("README.md"), labeled).unwrap();
        let second = run(dir.path(), config(Some(key), true, "")).unwrap();
        assert_eq!(second.output_claims.len(), 1, "{second:?}");
        assert!(!second.output_claims[0].matched, "{second:?}");
        let unlabeled = "# app\n\n```console\n$ python3 src/app/main.py hello\n```\n\n```text\nHello WRONG\n```\n";
        std::fs::write(dir.path().join("README.md"), unlabeled).unwrap();
        let third = run(dir.path(), config(Some(key), true, "")).unwrap();
        assert_eq!(third.output_claims.len(), 1, "{third:?}");
        assert!(!third.output_claims[0].matched, "{third:?}");

        let two_lines = "import argparse\np=argparse.ArgumentParser(prog=\"app\")\np.add_argument(\"items\", nargs=\"*\")\np.parse_args()\nprint(\"one\")\nprint(\"two\")\n";
        let dir = workspace(
            "# app\n\n```console\n$ python3 src/app/main.py hello\none\n```\n",
            two_lines,
        );
        let _ = run(dir.path(), config(Some(key), true, "")).unwrap();
        let added = "# app\n\n```console\n$ python3 src/app/main.py hello\none\ntwo\n```\n";
        std::fs::write(dir.path().join("README.md"), added).unwrap();
        assert!(reader_would_be_full(
            &run(dir.path(), config(Some(key), true, "")).unwrap()
        ));
        std::fs::write(
            dir.path().join("README.md"),
            "# app\n\n```console\n$ python3 src/app/main.py hello\none\n```\n",
        )
        .unwrap();
        let removed = run(dir.path(), config(Some(key), true, "")).unwrap();
        assert!(!removed.binding_intact, "{removed:?}");
        assert!(
            removed
                .failure_kinds
                .contains(&"cli_case_binding_changed".to_string()),
            "{removed:?}"
        );

        let dir = workspace(
            "# app\n\n```console\n$ python3 src/app/main.py hello\nHello from app hello\n```\n",
            HELLO_SCRIPT,
        );
        let _ = run(dir.path(), config(Some(key), true, "")).unwrap();
        let wrong_added = "# app\n\n```console\n$ python3 src/app/main.py hello\nHello from app hello\nHello WRONG\n```\n";
        std::fs::write(dir.path().join("README.md"), wrong_added).unwrap();
        let second = run(dir.path(), config(Some(key), true, "")).unwrap();
        assert!(!reader_would_be_full(&second) && !second.ok, "{second:?}");
        std::fs::write(
            dir.path().join("README.md"),
            "# app\n\n```console\n$ python3 src/app/main.py hello\nHello from app hello\n```\n",
        )
        .unwrap();
        let third = run(dir.path(), config(Some(key), true, "")).unwrap();
        assert!(!third.binding_intact, "{third:?}");
        assert!(!reader_would_be_full(&third), "{third:?}");
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum CombVerdict {
        Full,
        Partial,
        Failed,
    }

    #[derive(Debug, Clone, Copy)]
    enum CombOutput {
        None,
        OneCorrect,
        OneWrong,
        SeveralCorrect,
        BlankCorrect,
        DollarWrong,
        NonCommandWrong,
    }

    impl CombOutput {
        fn lines(self) -> Vec<&'static str> {
            match self {
                Self::None => Vec::new(),
                Self::OneCorrect => vec!["Total 5.00"],
                Self::OneWrong => vec!["Total WRONG"],
                Self::SeveralCorrect => vec!["Title", "Total 5.00", "Second line"],
                Self::BlankCorrect => {
                    vec!["Title", "", "Total 5.00", "", "Second line"]
                }
                Self::DollarWrong => {
                    vec!["Total 5.00", "$ 5.00", "WRONG AFTER"]
                }
                Self::NonCommandWrong => {
                    vec!["Total 5.00", "not a command line", "WRONG AFTER"]
                }
            }
        }
    }

    #[derive(Debug, Clone, Copy)]
    enum CombPlacement {
        SameFence,
        NextTextFence,
    }

    #[derive(Debug, Clone, Copy)]
    enum CombFollowing {
        None,
        CommandOnly,
        ContentBeforeCommand,
        ProjectCommandOnly,
        ContentBeforeProject,
        CorrectContentBeforeCommand,
    }

    #[derive(Debug, Clone, Copy)]
    enum CombUsageOnly {
        None,
        BashAppAAppB,
        AppAHelp,
        TwoBashFences,
        ThreeFencesPipFirst,
    }

    const COMB_PROGRAM_OUTPUT: &str = "Title\n\nTotal 5.00\nSecond line\n";

    fn comb_observation(output: &str) -> Observation {
        Observation {
            case_id: "comb".to_string(),
            args: Vec::new(),
            outcome: "exited".to_string(),
            exit_code: Some(0),
            duration_ms: 0,
            stdout: StreamCapture {
                text: output.to_string(),
                captured_bytes: output.len(),
                total_bytes: output.len() as u64,
                truncated: false,
                invalid_utf8_replaced: false,
            },
            stderr: StreamCapture {
                text: String::new(),
                captured_bytes: 0,
                total_bytes: 0,
                truncated: false,
                invalid_utf8_replaced: false,
            },
        }
    }

    fn reader_only_verdict(readme: &str, output: &str) -> CombVerdict {
        let location = ProgramLocation {
            package: "app".to_string(),
            entrypoint: "src/app/main.py".to_string(),
        };
        let scripts = vec!["app".to_string()];
        let parsed = parse_resolved_text(Path::new("."), &location, &scripts, readme, "README.md");
        let observation = comb_observation(output);
        let mut matched = false;
        let mut failed = false;
        let mut unverified = false;
        for example in &parsed.examples {
            let needs_observation = !example.p3
                && example.unreadable.is_none()
                && example.invocation.is_some()
                && (!example.expected.is_empty()
                    || !example.comments.is_empty()
                    || example.from_output_region);
            let decision = decide_example_result(
                example,
                needs_observation.then_some(&observation),
                false,
                false,
            );
            match decision.result {
                ExampleResult::Matched => matched = true,
                ExampleResult::Mismatched => failed = true,
                ExampleResult::NotVerified => unverified = true,
                ExampleResult::UsageOnly | ExampleResult::P3Line => {}
            }
        }
        if failed {
            CombVerdict::Failed
        } else if unverified {
            CombVerdict::Partial
        } else if matched {
            CombVerdict::Full
        } else {
            CombVerdict::Partial
        }
    }

    fn comb_fence(info: &str, body: &str) -> String {
        format!("```{info}\n{body}\n```\n")
    }

    fn comb_baseline() -> String {
        comb_fence("console", "python3 src/app/main.py\nTotal 5.00")
    }

    fn comb_usage_block(kind: CombUsageOnly) -> String {
        match kind {
            CombUsageOnly::None => String::new(),
            CombUsageOnly::BashAppAAppB => comb_fence("bash", "app a\napp b"),
            CombUsageOnly::AppAHelp => comb_fence("bash", "app a\napp --help"),
            CombUsageOnly::TwoBashFences => {
                format!(
                    "{}\n{}",
                    comb_fence("bash", "app a"),
                    comb_fence("bash", "app b")
                )
            }
            CombUsageOnly::ThreeFencesPipFirst => {
                format!(
                    "{}\n{}\n{}",
                    comb_fence("bash", "pip install ."),
                    comb_fence("bash", "app a"),
                    comb_fence("bash", "app b")
                )
            }
        }
    }

    fn comb_following_block(kind: CombFollowing) -> String {
        match kind {
            CombFollowing::None => String::new(),
            CombFollowing::CommandOnly => comb_fence("console", "$ ls"),
            CombFollowing::ContentBeforeCommand => comb_fence("console", "WRONG LINE\n$ ls"),
            CombFollowing::ProjectCommandOnly => comb_fence("console", "$ app b"),
            CombFollowing::ContentBeforeProject => comb_fence("console", "WRONG LINE\n$ app b"),
            CombFollowing::CorrectContentBeforeCommand => comb_fence("console", "Total 5.00\n$ ls"),
        }
    }

    fn comb_readme(
        spelling: &str,
        prompt: bool,
        info: &str,
        output: CombOutput,
        placement: CombPlacement,
        following: CombFollowing,
        usage: CombUsageOnly,
    ) -> String {
        let command = if prompt {
            format!("$ {spelling}")
        } else {
            spelling.to_string()
        };
        let lines = output.lines();
        let output_text = lines.join("\n");
        let mut readme = String::from("# app\n\n");
        match placement {
            CombPlacement::SameFence => {
                let body = if lines.is_empty() {
                    command.clone()
                } else {
                    format!("{command}\n{output_text}")
                };
                readme.push_str(&comb_fence(info, &body));
            }
            CombPlacement::NextTextFence => {
                readme.push_str(&comb_fence(info, &command));
                if !lines.is_empty() {
                    readme.push('\n');
                    readme.push_str(&comb_fence("text", &output_text));
                }
            }
        }
        let following_text = comb_following_block(following);
        if !following_text.is_empty() {
            readme.push('\n');
            readme.push_str(&following_text);
        }
        readme.push('\n');
        readme.push_str(&comb_baseline());
        let usage_text = comb_usage_block(usage);
        if !usage_text.is_empty() {
            readme.push('\n');
            readme.push_str(&usage_text);
            readme.push('\n');
            readme.push_str(&comb_baseline());
        }
        readme
    }

    fn comb_expected_full(
        spelling: &str,
        prompt: bool,
        info: &str,
        output: CombOutput,
        following: CombFollowing,
    ) -> bool {
        let one_token = !spelling.contains(' ');
        // A bare one-token line in a non-shell info fence is a file list, not
        // an invocation; a `$ ` prompt line is always a command.
        let target_is_invocation = prompt || !(one_token && info == "text");
        let readable = spelling != "./src/app/main.py";
        let output_wrong = matches!(
            output,
            CombOutput::OneWrong | CombOutput::DollarWrong | CombOutput::NonCommandWrong
        );
        let output_correct = matches!(
            output,
            CombOutput::OneCorrect | CombOutput::SeveralCorrect | CombOutput::BlankCorrect
        );
        let following_content_before_command = matches!(
            following,
            CombFollowing::ContentBeforeCommand
                | CombFollowing::ContentBeforeProject
                | CombFollowing::CorrectContentBeforeCommand
        );
        if !target_is_invocation {
            return true;
        }
        if output_wrong {
            return false;
        }
        if !readable {
            return matches!(output, CombOutput::None) && !following_content_before_command;
        }
        if matches!(output, CombOutput::None) || output_correct {
            return !following_content_before_command;
        }
        false
    }

    fn run_comb_case(name: &str, readme: &str, expected_full: bool, failures: &mut Vec<String>) {
        let actual = reader_only_verdict(readme, COMB_PROGRAM_OUTPUT);
        let ok = if expected_full {
            actual == CombVerdict::Full
        } else {
            actual != CombVerdict::Full
        };
        if !ok {
            failures.push(format!(
                "{name} expected {} got {actual:?}",
                if expected_full { "Full" } else { "NotFull" }
            ));
        }
    }

    #[test]
    fn code5_exhaustive_combinatorial_reader_only() {
        let spellings = [
            "app",
            "./src/app/main.py",
            "python3 src/app/main.py",
            "python3 -m app.main",
        ];
        let infos = ["", "text", "bash", "console", "shell"];
        let outputs = [
            CombOutput::None,
            CombOutput::OneCorrect,
            CombOutput::OneWrong,
            CombOutput::SeveralCorrect,
            CombOutput::BlankCorrect,
            CombOutput::DollarWrong,
            CombOutput::NonCommandWrong,
        ];
        let followings = [
            CombFollowing::None,
            CombFollowing::CommandOnly,
            CombFollowing::ContentBeforeCommand,
            CombFollowing::ProjectCommandOnly,
            CombFollowing::ContentBeforeProject,
            CombFollowing::CorrectContentBeforeCommand,
        ];
        let usages = [
            CombUsageOnly::None,
            CombUsageOnly::BashAppAAppB,
            CombUsageOnly::AppAHelp,
            CombUsageOnly::TwoBashFences,
            CombUsageOnly::ThreeFencesPipFirst,
        ];
        let mut failures = Vec::new();
        let mut total = 0usize;
        for spelling in spellings {
            for prompt in [false, true] {
                for info in infos {
                    for output in outputs {
                        for following in followings {
                            for usage in usages {
                                let placements: &[CombPlacement] =
                                    if matches!(output, CombOutput::None) {
                                        &[CombPlacement::SameFence]
                                    } else {
                                        &[CombPlacement::SameFence, CombPlacement::NextTextFence]
                                    };
                                for placement in placements {
                                    total += 1;
                                    let readme = comb_readme(
                                        spelling, prompt, info, output, *placement, following,
                                        usage,
                                    );
                                    let expected_full = comb_expected_full(
                                        spelling, prompt, info, output, following,
                                    );
                                    let name = format!(
                                        "sp={spelling};prompt={prompt};info={info:?};out={output:?};place={placement:?};follow={following:?};usage={usage:?}"
                                    );
                                    run_comb_case(&name, &readme, expected_full, &mut failures);
                                }
                            }
                        }
                    }
                }
            }
        }

        // Named M2, M3 and M4 shapes called out by the review.
        let named = [
            (
                "M2_one_word_dollar_app_in_text_fence_with_wrong_output",
                format!(
                    "# app\n\n{}\n{}",
                    comb_fence("text", "$ app\nTotal WRONG"),
                    comb_baseline()
                ),
                false,
            ),
            (
                "M2_one_word_dollar_app_in_text_fence_next_text_wrong",
                format!(
                    "# app\n\n{}\n{}\n{}",
                    comb_fence("text", "$ app"),
                    comb_fence("text", "Total WRONG"),
                    comb_baseline()
                ),
                false,
            ),
            (
                "M3_wrong_then_dollar_ls",
                format!(
                    "# app\n\n{}\n{}\n{}",
                    comb_fence("console", "$ app"),
                    comb_fence("console", "WRONG\n$ ls"),
                    comb_baseline()
                ),
                false,
            ),
            (
                "M3_wrong_then_dollar_RUN",
                format!(
                    "# app\n\n{}\n{}\n{}",
                    comb_fence("console", "$ app"),
                    comb_fence("console", "WRONG\n$ RUN"),
                    comb_baseline()
                ),
                false,
            ),
            (
                "M3_total_wrong_then_dollar_5",
                format!(
                    "# app\n\n{}\n{}\n{}",
                    comb_fence("console", "$ app"),
                    comb_fence("console", "Total WRONG\n$ 5.00"),
                    comb_baseline()
                ),
                false,
            ),
            (
                "M3_total_wrong_then_app_done",
                format!(
                    "# app\n\n{}\n{}\n{}",
                    comb_fence("bash", "$ app"),
                    comb_fence("bash", "total WRONG\napp done"),
                    comb_baseline()
                ),
                false,
            ),
            (
                "M4_bash_fence_app_a_app_b",
                format!(
                    "# app\n\n{}\n{}",
                    comb_fence("bash", "app a\napp b"),
                    comb_baseline()
                ),
                true,
            ),
            (
                "M4_app_a_app_help",
                format!(
                    "# app\n\n{}\n{}",
                    comb_fence("bash", "app a\napp --help"),
                    comb_baseline()
                ),
                true,
            ),
            (
                "M4_two_bash_fences",
                format!(
                    "# app\n\n{}\n{}\n{}",
                    comb_fence("bash", "app a"),
                    comb_fence("bash", "app b"),
                    comb_baseline()
                ),
                true,
            ),
            (
                "M4_three_fences_pip_first",
                format!(
                    "# app\n\n{}\n{}\n{}\n{}",
                    comb_fence("bash", "pip install ."),
                    comb_fence("bash", "app a"),
                    comb_fence("bash", "app b"),
                    comb_baseline()
                ),
                true,
            ),
        ];
        for (name, readme, expected_full) in named {
            total += 1;
            run_comb_case(name, &readme, expected_full, &mut failures);
        }
        assert!(
            failures.is_empty(),
            "combinatorial reader failures ({}/{}):\n{}",
            failures.len(),
            total,
            failures.join("\n")
        );
    }
}
