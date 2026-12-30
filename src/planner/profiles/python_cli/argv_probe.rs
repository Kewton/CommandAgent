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

mod freeze;
mod resolved_reader;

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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unverified_readme_lines: Vec<String>,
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
        return resolved_reader::run_resolved(root, &config);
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
        unverified_readme_lines: Vec::new(),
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
    let path = dir.join(name);
    let src = root.join("src");
    let body = format!(
        "import importlib, sys\npath = {}\nif path not in sys.path: sys.path.insert(0, path)\nmod = importlib.import_module({})\nfn = getattr(mod, {})\nsys.exit(fn())\n",
        serde_json::to_string(&src.to_string_lossy())?,
        serde_json::to_string(&module)?,
        serde_json::to_string(&function)?,
    );
    let outcome =
        crate::tools::host_write::write_file_status(root, &path, body.as_bytes(), "console_shim")?;
    if outcome == crate::tools::host_write::MutationOutcome::Refused {
        let reason = crate::tools::host_write::last_refusal_reason(root)
            .unwrap_or_else(|| "host write refused by --allow policy".to_string());
        return Err(anyhow!(
            "{reason}: console shim `{name}` is required for this example"
        ));
    }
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
use resolved_reader::*;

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

    const TOTAL_SCRIPT: &str = r#"import argparse

parser = argparse.ArgumentParser(prog="app")
parser.add_argument("items", nargs="*")
parser.parse_args()
print("Total 5.00")
"#;

    fn total_readme(extra: &str) -> String {
        format!("# app\n\n```console\n$ python3 src/app/main.py a b\nTotal 5.00\n```\n\n{extra}")
    }

    fn assert_unverified_contains(report: &Report, lines: &[&str]) {
        for line in lines {
            assert!(
                report
                    .unverified_readme_lines
                    .iter()
                    .any(|item| item == line),
                "missing {line}; list={:?}; report={report:?}",
                report.unverified_readme_lines
            );
        }
    }

    #[test]
    fn bcode_b1_labeled_fence_without_previous_example_is_ordinary() {
        let wrong = "# app\n\nOutput example:\n\n```console\n$ python3 src/app/main.py a b\ncount=WRONG\n```\n";
        let dir = workspace(wrong, COUNT_SCRIPT);
        let report = run_report(dir.path());
        assert!(!report.ok, "{report:?}");
        assert_eq!(report.output_claims.len(), 1, "{report:?}");
        assert!(!report.output_claims[0].matched, "{report:?}");

        let right =
            "# app\n\nOutput example:\n\n```console\n$ python3 src/app/main.py a b\ncount=2\n```\n";
        let dir = workspace(right, COUNT_SCRIPT);
        let report = run_report(dir.path());
        assert!(report.ok, "{report:?}");
        assert_eq!(report.output_claims.len(), 1, "{report:?}");
        assert!(report.output_claims[0].matched, "{report:?}");
        assert!(report.unverified_readme_lines.is_empty(), "{report:?}");

        let no_command = "# app\n\nOutput example:\n\n```text\nWRONG\n```\n";
        let dir = workspace(no_command, COUNT_SCRIPT);
        let report = run_report(dir.path());
        assert!(!report.ok, "{report:?}");
        assert_unverified_contains(&report, &["README.md:6"]);
    }

    #[test]
    fn bcode_b5_attached_module_forms_and_package_form() {
        for (command, form) in [
            ("python3 -mapp.main a b", LaunchForm::Module),
            (
                "PYTHONPATH=src python3 -mapp.main a b",
                LaunchForm::EnvModule,
            ),
        ] {
            let readme = format!("# app\n\n```console\n$ {command}\ncount=2\n```\n");
            let dir = workspace(&readme, COUNT_SCRIPT);
            let report = run_report(dir.path());
            assert!(report.ok, "{command}: {report:?}");
            assert_eq!(
                report.binding.cases[0].launch_form,
                Some(form),
                "{command}: {report:?}"
            );
            assert_eq!(report.output_claims.len(), 1, "{command}: {report:?}");
            assert!(report.output_claims[0].matched, "{command}: {report:?}");
        }
        let wrong = "# app\n\n```console\n$ python3 -mapp.main a b\ncount=WRONG\n```\n";
        let dir = workspace(wrong, COUNT_SCRIPT);
        let report = run_report(dir.path());
        assert!(!report.ok, "{report:?}");
        assert_eq!(report.output_claims.len(), 1, "{report:?}");
        assert!(!report.output_claims[0].matched, "{report:?}");

        // Package form: src/app/__main__.py accepts `-m app` and `-mapp`.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("pyproject.toml"),
            "[project]\nname = \"app\"\nversion = \"0.1.0\"\n\n[project.scripts]\napp = \"app.__main__:main\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join("src/app")).unwrap();
        std::fs::write(dir.path().join("src/app/__main__.py"), COUNT_SCRIPT).unwrap();
        std::fs::write(
            dir.path().join("README.md"),
            "# app\n\n```console\n$ python3 -mapp a b\ncount=2\n```\n\n```console\n$ python3 -m app a b\ncount=2\n```\n",
        )
        .unwrap();
        let report = run(
            dir.path(),
            Config::resolved(
                ProgramLocation {
                    package: "app".to_string(),
                    entrypoint: "src/app/__main__.py".to_string(),
                },
                vec!["app".to_string()],
                &["README.md".to_string()],
                TEST_TIMEOUT,
                Some("run_start:1:0".to_string()),
                true,
                String::new(),
            ),
        )
        .unwrap();
        assert!(report.ok, "{report:?}");
        assert_eq!(report.output_claims.len(), 2, "{report:?}");
        assert!(
            report.output_claims.iter().all(|claim| claim.matched),
            "{report:?}"
        );
        assert!(report.unverified_readme_lines.is_empty(), "{report:?}");
    }

    #[test]
    fn bcode_one_rule_exact_shapes_and_verdicts_unchanged() {
        // B2: output lines `$ 5M`, `$ 5.00USD`, `$ USD 5.00` read as another command.
        for value in ["5M", "5.00USD", "USD 5.00"] {
            let readme = format!(
                "# app\n\n```console\n$ python3 src/app/main.py a b\nTotal 5.00\n$ {value}\nWRONG AFTER\n```\n"
            );
            let dir = workspace(&readme, TOTAL_SCRIPT);
            let report = run_report(dir.path());
            assert!(report.ok, "{value}: {report:?}");
            assert_unverified_contains(&report, &["README.md:6", "README.md:7"]);
        }

        // B3: after a command-only fence, next fence has `app WRONG 9` then `$ ls`.
        let b3 = total_readme("```console\n$ app zzz\n```\n\n```console\napp WRONG 9\n$ ls\n```\n");
        let dir = workspace(&b3, TOTAL_SCRIPT);
        let report = run_report(dir.path());
        assert!(report.ok, "B3: {report:?}");
        assert_unverified_contains(&report, &["README.md:9", "README.md:13", "README.md:14"]);

        // B3 direct: next fence right after a fully correct example.
        let b3_direct = total_readme("```console\napp WRONG 9\n$ ls\n```\n");
        let dir = workspace(&b3_direct, TOTAL_SCRIPT);
        let report = run_report(dir.path());
        assert!(report.ok, "B3 direct: {report:?}");
        assert_unverified_contains(&report, &["README.md:9", "README.md:10"]);

        // B4: after a command-only fence, next fence has `saved WRONG by app`.
        let b4 =
            total_readme("```console\n$ app zzz\n```\n\n```console\nsaved WRONG by app\n```\n");
        let dir = workspace(&b4, TOTAL_SCRIPT);
        let report = run_report(dir.path());
        assert!(report.ok, "B4: {report:?}");
        assert_unverified_contains(&report, &["README.md:9", "README.md:13"]);

        // B4 direct: next fence right after a fully correct example.
        let b4_direct = total_readme("```console\nsaved WRONG by app\n```\n");
        let dir = workspace(&b4_direct, TOTAL_SCRIPT);
        let report = run_report(dir.path());
        assert!(report.ok, "B4 direct: {report:?}");
        assert_unverified_contains(&report, &["README.md:9"]);

        // B6: documented unreadable invocations with WRONG under the command.
        let b6 = total_readme(
            "```console\ncd src/app && python3 main.py x\nWRONG\n```\n\n```console\npython3 src/app x\nWRONG\n```\n",
        );
        let dir = workspace(&b6, TOTAL_SCRIPT);
        let report = run_report(dir.path());
        assert!(report.ok, "B6: {report:?}");
        assert_unverified_contains(
            &report,
            &[
                "README.md:9",
                "README.md:10",
                "README.md:14",
                "README.md:15",
            ],
        );

        // B7: non-shell fence labels with one-word `app` and WRONG.
        let b7 = total_readme(
            "```powershell\napp\nWRONG\n```\n\n```sh-session\napp\nWRONG\n```\n\n```fish\napp\nWRONG\n```\n\n```console\nsrc\\app\\main.py\n```\n",
        );
        let dir = workspace(&b7, TOTAL_SCRIPT);
        let report = run_report(dir.path());
        assert!(report.ok, "B7: {report:?}");
        assert_unverified_contains(
            &report,
            &[
                "README.md:9",
                "README.md:10",
                "README.md:14",
                "README.md:15",
                "README.md:19",
                "README.md:20",
                "README.md:24",
            ],
        );
    }

    #[test]
    fn bcode_fully_verified_readme_has_empty_list() {
        let dir = workspace(
            "```console\n$ python3 src/app/main.py a b\ncount=2\n```\n",
            COUNT_SCRIPT,
        );
        let report = run_report(dir.path());
        assert!(report.ok, "{report:?}");
        assert!(report.unverified_readme_lines.is_empty(), "{report:?}");
        let serialized = serde_json::to_value(&report).unwrap();
        assert!(
            serialized.get("unverified_readme_lines").is_none(),
            "{serialized}"
        );
        let mut old = serialized;
        old.as_object_mut()
            .unwrap()
            .remove("unverified_readme_lines");
        let parsed: Report = serde_json::from_value(old).unwrap();
        assert!(parsed.unverified_readme_lines.is_empty(), "{parsed:?}");
    }

    #[test]
    fn bcode_report_serializes_sorted_deduplicated_list() {
        let dir = workspace(
            "# app\n\n```console\n$ python3 src/app/main.py a b\ncount=2\n```\n\n```text\nWRONG\nWRONG\n```\n",
            COUNT_SCRIPT,
        );
        let report = run_report(dir.path());
        assert!(report.ok, "{report:?}");
        assert_eq!(
            report.unverified_readme_lines,
            vec!["README.md:9".to_string(), "README.md:10".to_string()],
            "{report:?}"
        );
        let serialized = serde_json::to_value(&report).unwrap();
        assert_eq!(
            serialized["unverified_readme_lines"],
            serde_json::json!(["README.md:9", "README.md:10"])
        );
    }

    fn reader_only_unverified_lines(readme: &str) -> Vec<String> {
        let location = ProgramLocation {
            package: "app".to_string(),
            entrypoint: "src/app/main.py".to_string(),
        };
        let scripts = vec!["app".to_string()];
        let parsed = parse_resolved_text(Path::new("."), &location, &scripts, readme, "README.md");
        let observation = comb_observation(COMB_PROGRAM_OUTPUT);
        let mut verified = Vec::new();
        for (index, example) in parsed.examples.iter().enumerate() {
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
            if matches!(decision.result, ExampleResult::Matched) {
                verified.push(index);
            }
        }
        unverified_readme_lines_for(&parsed, &verified)
    }

    #[test]
    fn bcode_b5_package_attached_wrong_output_and_unrelated_module_token() {
        for command in ["python3 -mapp a b", "python3 -m app a b"] {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(
                dir.path().join("pyproject.toml"),
                "[project]\nname = \"app\"\nversion = \"0.1.0\"\n\n[project.scripts]\napp = \"app.__main__:main\"\n",
            )
            .unwrap();
            std::fs::create_dir_all(dir.path().join("src/app")).unwrap();
            std::fs::write(dir.path().join("src/app/__main__.py"), COUNT_SCRIPT).unwrap();
            std::fs::write(
                dir.path().join("README.md"),
                format!("# app\n\n```console\n$ {command}\ncount=WRONG\n```\n"),
            )
            .unwrap();
            let report = run(
                dir.path(),
                Config::resolved(
                    ProgramLocation {
                        package: "app".to_string(),
                        entrypoint: "src/app/__main__.py".to_string(),
                    },
                    vec!["app".to_string()],
                    &["README.md".to_string()],
                    TEST_TIMEOUT,
                    Some("run_start:1:0".to_string()),
                    true,
                    String::new(),
                ),
            )
            .unwrap();
            assert!(!report.ok, "{command}: {report:?}");
            assert_eq!(report.output_claims.len(), 1, "{command}: {report:?}");
            assert!(!report.output_claims[0].matched, "{command}: {report:?}");
            assert_eq!(
                report.unverified_readme_lines,
                vec!["README.md:4".to_string(), "README.md:5".to_string()],
                "{command}: {report:?}"
            );
        }

        // An unrelated -module token stays a non-match.
        let readme = "# app\n\n```console\n$ python3 src/app/main.py a b\ncount=2\n```\n\n```text\npython3 -module a b\nWRONG\n```\n";
        let dir = workspace(readme, COUNT_SCRIPT);
        let report = run_report(dir.path());
        assert!(report.ok, "{report:?}");
        assert_eq!(
            report.unverified_readme_lines,
            vec!["README.md:9".to_string(), "README.md:10".to_string()],
            "{report:?}"
        );
    }

    fn assert_unverified_exact(report: &Report, expected: &[&str]) {
        let mut expected = expected
            .iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>();
        expected.sort_by(|left, right| {
            let line_key = |value: &str| {
                value
                    .rsplit_once(':')
                    .map_or((value.to_string(), usize::MAX), |(source, line)| {
                        (
                            source.to_string(),
                            line.parse::<usize>().unwrap_or(usize::MAX),
                        )
                    })
            };
            line_key(left)
                .cmp(&line_key(right))
                .then_with(|| left.cmp(right))
        });
        assert_eq!(
            report.unverified_readme_lines, expected,
            "report={report:?}"
        );
    }

    #[test]
    fn bcode_one_rule_extra_fences_and_b2_shapes_are_listed() {
        let extra = "# app\n\n```console\n$ python3 src/app/main.py a b\ncount=2\n```\n\n```bash\npip install .\n```\n\n```bash\npytest\n```\n\n```bash\npython3 -m unittest discover\n```\n\n```text\nsrc/app/main.py\nREADME.md\n```\n\n```json\n{\"name\": \"app\"}\n```\n";
        let dir = workspace(extra, COUNT_SCRIPT);
        let report = run_report(dir.path());
        assert!(report.ok, "{report:?}");
        assert_unverified_exact(
            &report,
            &[
                "README.md:9",
                "README.md:13",
                "README.md:17",
                "README.md:21",
                "README.md:22",
                "README.md:26",
            ],
        );

        let dollar_pip =
            "# app\n\n```console\n$ python3 src/app/main.py a b\ncount=2\n$ pip install .\n```\n";
        let dir = workspace(dollar_pip, COUNT_SCRIPT);
        let report = run_report(dir.path());
        assert!(report.ok, "{report:?}");
        assert_unverified_exact(&report, &["README.md:6"]);

        let pip_after_usage = "# app\n\n```console\n$ python3 src/app/main.py a b\n```\n\n```bash\npip install .\n```\n";
        let dir = workspace(pip_after_usage, COUNT_SCRIPT);
        let report = run_report(dir.path());
        assert!(!report.ok, "{report:?}");
        assert!(report.output_claims.is_empty(), "{report:?}");
        assert!(
            !report
                .failure_kinds
                .contains(&"cli_output_claims:observed_stdout_mismatch".to_string()),
            "{report:?}"
        );
        assert_unverified_exact(&report, &["README.md:4", "README.md:8"]);
    }

    #[test]
    fn bcode_one_rule_unreadable_and_unclosed_lines_are_listed() {
        let unreadable = "# app\n\n```console\n$ python3 src/app/main.py a b\ncount=2\n```\n\n```console\nuv run app x\ncount=2\n```\n";
        let dir = workspace(unreadable, COUNT_SCRIPT);
        let report = run_report(dir.path());
        assert!(!report.ok, "{report:?}");
        assert_eq!(report.output_claims.len(), 1, "{report:?}");
        assert!(report.output_claims[0].matched, "{report:?}");
        assert_unverified_exact(&report, &["README.md:9", "README.md:10"]);

        let unclosed = "# app\n\n```console\n$ python3 src/app/main.py a b\ncount=2\n```\n\n```bash\nunclosed WRONG\n";
        let dir = workspace(unclosed, COUNT_SCRIPT);
        let report = run_report(dir.path());
        assert!(report.ok, "{report:?}");
        assert_unverified_exact(&report, &["README.md:9"]);
    }

    #[test]
    fn bcode_one_rule_b4_partial_and_full_shapes_keep_verdicts() {
        // Partial: unlabeled mismatch with a passing example (unverified, not failed).
        let mismatch = "# app\n\n```console\n$ python3 src/app/main.py a b\ncount=2\n```\n\n```console\n$ python3 src/app/main.py c\n```\n\n```text\nwrong\n```\n";
        let dir = workspace(mismatch, COUNT_SCRIPT);
        let report = run_report(dir.path());
        assert!(!report.ok, "{report:?}");
        assert!(
            !report
                .failure_kinds
                .contains(&"cli_output_claims:observed_stdout_mismatch".to_string()),
            "{report:?}"
        );
        assert_unverified_exact(&report, &["README.md:9", "README.md:13"]);

        // Partial: owner-other content after a verified example.
        let owner_other = "# app\n\n```console\n$ python3 src/app/main.py a b\ncount=2\n```\n\n```console\n$ pip install .\npython3 src/app/main.py c\nWRONG\n```\n";
        let dir = workspace(owner_other, COUNT_SCRIPT);
        let report = run_report(dir.path());
        assert!(!report.ok, "{report:?}");
        assert!(
            !report
                .failure_kinds
                .contains(&"cli_output_claims:observed_stdout_mismatch".to_string()),
            "{report:?}"
        );
        assert_unverified_exact(&report, &["README.md:9", "README.md:10", "README.md:11"]);

        // Partial: saved-path output in an unlabeled command.
        let saved_path =
            "# app\n\n```console\npython3 src/app/main.py a b\nsaved to out/app now WRONG\n```\n";
        let dir = workspace(saved_path, COUNT_SCRIPT);
        let report = run_report(dir.path());
        assert!(!report.ok, "{report:?}");
        assert_unverified_exact(&report, &["README.md:4", "README.md:5"]);

        // Partial: pipe-looking content in the next fence.
        let pipe_next = "# app\n\n```console\n$ python3 src/app/main.py a b\ncount=2\n```\n\n```console\n$ python3 src/app/main.py c\n```\n\n```text\na | b\n```\n";
        let dir = workspace(pipe_next, COUNT_SCRIPT);
        let report = run_report(dir.path());
        assert!(!report.ok, "{report:?}");
        assert_unverified_exact(&report, &["README.md:9", "README.md:13"]);

        // Full: read-as-command content and a heading comment are listed, not owned.
        let console_script = r#"import argparse

def main():
    parser = argparse.ArgumentParser(prog="app")
    parser.add_argument("items", nargs="*")
    args = parser.parse_args()
    print("Hello from app " + " ".join(args.items))

if __name__ == "__main__":
    main()
"#;
        let read_as_command = "# app\n\n```console\n$ python3 src/app/main.py a b\nHello from app a b\n```\n\n```console\n$ python3 src/app/main.py c\n```\n\n```console\napp wrote 3\n```\n";
        let dir = workspace(read_as_command, console_script);
        let report = run_report(dir.path());
        assert!(report.ok, "{report:?}");
        assert!(
            report
                .resolved_read_as_command_lines
                .contains(&"README.md:13".to_string()),
            "{report:?}"
        );
        assert_unverified_exact(&report, &["README.md:9", "README.md:13"]);

        let heading = "# app\n\n```console\n$ python3 src/app/main.py a b\ncount=2\n\n# Next example\n$ python3 src/app/main.py c\ncount=1\n```\n";
        let dir = workspace(heading, COUNT_SCRIPT);
        let report = run_report(dir.path());
        assert!(report.ok, "{report:?}");
        assert_unverified_exact(&report, &["README.md:7"]);
    }

    #[test]
    fn bcode_one_rule_stdin_matched_examples_owned_and_unreadable_listed() {
        let dir = workspace(
            "# app\n\n```console\n$ printf 'x\\n' | python3 src/app/main.py\nlines=1\n```\n\n```console\n$ python3 src/app/main.py < data.txt\nlines=2\n```\n",
            COUNT_SCRIPT,
        );
        std::fs::write(dir.path().join("data.txt"), "a\nb\n").unwrap();
        let report = run_report(dir.path());
        assert!(report.ok, "{report:?}");
        assert_eq!(report.output_claims.len(), 2, "{report:?}");
        assert!(
            report.output_claims.iter().all(|claim| claim.matched),
            "{report:?}"
        );
        assert!(report.unverified_readme_lines.is_empty(), "{report:?}");

        let dir = workspace(
            "# app\n\n```console\n$ python3 src/app/main.py < missing.txt\napp:hello\n```\n",
            COUNT_SCRIPT,
        );
        let report = run_report(dir.path());
        assert!(!report.ok, "{report:?}");
        assert_unverified_exact(&report, &["README.md:4", "README.md:5"]);
    }

    #[test]
    fn bcode_trailing_comment_140_known_limit_combinations_stay_full() {
        // Known limit, pending decision: a correct example whose output is
        // matched via a trailing comment followed by a wrong-looking fence
        // still ends Full. These 140 combinations (4 spellings x 5 fence infos
        // x 7 following fences) document that current reader behavior.
        let spellings = [
            "app",
            "python3 src/app/main.py",
            "python3 -m app.main",
            "python3 -mapp.main",
        ];
        let infos = ["", "text", "bash", "console", "shell"];
        let followings = [
            "WRONG\n$ app b",
            "WRONG",
            "WRONG\n$ ls",
            "WRONG\n$ app --help",
            "saved WRONG by app",
            "app WRONG 9\n$ ls",
            "WRONG\n$ python3 src/app/main.py c",
        ];
        let mut known_limit_cases = Vec::new();
        for spelling in spellings {
            for info in infos {
                for following in followings {
                    let readme = format!(
                        "# app\n\n```{info}\n$ {spelling} zzz  # Total 5.00\n```\n\n```console\n{following}\n```\n"
                    );
                    let name = format!("sp={spelling};info={info:?};follow={following:?}");
                    assert_eq!(
                        reader_only_verdict(&readme, COMB_PROGRAM_OUTPUT),
                        CombVerdict::Full,
                        "{name}: {readme}"
                    );
                    let listed = reader_only_unverified_lines(&readme);
                    assert!(
                        listed.contains(&"README.md:8".to_string()),
                        "{name}: {listed:?}"
                    );
                    if following == "WRONG\n$ app b" {
                        assert!(
                            listed.contains(&"README.md:9".to_string()),
                            "{name}: {listed:?}"
                        );
                    }
                    known_limit_cases.push(name);
                }
            }
        }
        assert_eq!(known_limit_cases.len(), 140);
        known_limit_cases.sort();
        known_limit_cases.dedup();
        assert_eq!(known_limit_cases.len(), 140);
    }

    #[test]
    fn bcode_trailing_comment_known_limit_stays_full_and_is_listed() {
        let script = "import argparse\n\ndef main():\n    parser = argparse.ArgumentParser(prog=\"app\")\n    parser.add_argument(\"items\", nargs=\"*\")\n    parser.parse_args()\n    print(\"Total 5.00\")\n\nif __name__ == \"__main__\":\n    main()\n";
        let readme = "# app\n\n```console\n$ app zzz  # Total 5.00\n```\n\n```console\nWRONG\n$ app b\n```\n";
        let dir = workspace(readme, script);
        let report = run_report(dir.path());
        assert!(report.ok, "{report:?}");
        assert_unverified_contains(&report, &["README.md:8", "README.md:9"]);
    }

    #[test]
    fn a2_following_bash_fences_after_correct_example_stay_full() {
        let base = "# app\n\n```console\n$ python3 src/app/main.py a b\ncount=2\n```\n\n";
        for fence in [
            "```bash\npip install .\napp b\n```\n",
            "```bash\nmkdir out\npython3 src/app/main.py --out out\n```\n",
            "```bash\ncd proj\npython3 src/app/main.py b\n```\n",
            "```bash\nexport X=1\napp b\n```\n",
        ] {
            let readme = format!("{base}{fence}");
            let dir = workspace(&readme, COUNT_SCRIPT);
            let report = run_report(dir.path());
            assert!(reader_would_be_full(&report), "{fence}: {report:?}");
            assert!(report.ok, "{fence}: {report:?}");
            assert_eq!(report.output_claims.len(), 1, "{fence}: {report:?}");
            assert!(report.output_claims[0].matched, "{fence}: {report:?}");
            assert!(
                report.resolved_unverified_output_lines.is_empty(),
                "{fence}: {report:?}"
            );
            assert!(
                report.resolved_fence_unverified_lines.is_empty(),
                "{fence}: {report:?}"
            );
        }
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

        fn is_wrong_output(self) -> bool {
            matches!(
                self,
                Self::OneWrong | Self::DollarWrong | Self::NonCommandWrong
            )
        }

        fn is_correct_output(self) -> bool {
            matches!(
                self,
                Self::OneCorrect | Self::SeveralCorrect | Self::BlankCorrect
            )
        }
    }

    #[derive(Debug, Clone, Copy)]
    struct CombSpelling {
        text: &'static str,
        one_word: bool,
        readable: bool,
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
        spelling: CombSpelling,
        prompt: bool,
        info: &str,
        output: CombOutput,
        placement: CombPlacement,
        following: CombFollowing,
        usage: CombUsageOnly,
    ) -> String {
        let command = if prompt {
            format!("$ {}", spelling.text)
        } else {
            spelling.text.to_string()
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
        spelling: CombSpelling,
        prompt: bool,
        info: &str,
        output: CombOutput,
        following: CombFollowing,
    ) -> bool {
        let target_is_invocation = prompt || !(spelling.one_word && info == "text");
        let following_content_before_command = matches!(
            following,
            CombFollowing::ContentBeforeCommand
                | CombFollowing::ContentBeforeProject
                | CombFollowing::CorrectContentBeforeCommand
        );
        if output.is_wrong_output() {
            return false;
        }
        if !target_is_invocation {
            return true;
        }
        if !spelling.readable {
            return matches!(output, CombOutput::None) && !following_content_before_command;
        }
        if matches!(output, CombOutput::None) {
            return !following_content_before_command;
        }
        if output.is_correct_output() {
            return true;
        }
        false
    }

    fn run_comb_case(
        name: &str,
        readme: &str,
        expected_full: bool,
        wrong_output: bool,
        known_limit: &[&str],
        known_limit_hits: &mut Vec<String>,
        failures: &mut Vec<String>,
    ) {
        let actual = reader_only_verdict(readme, COMB_PROGRAM_OUTPUT);
        let ok = if expected_full {
            actual == CombVerdict::Full
        } else {
            actual != CombVerdict::Full
        };
        if ok {
            return;
        }
        if !expected_full && wrong_output && actual == CombVerdict::Full {
            if known_limit.contains(&name) {
                known_limit_hits.push(name.to_string());
            } else {
                failures.push(format!(
                    "{name} expected NotFull got Full (new wrong-output Full; add to known limits only with a recorded decision)"
                ));
            }
            return;
        }
        failures.push(format!(
            "{name} expected {} got {actual:?}",
            if expected_full { "Full" } else { "NotFull" }
        ));
    }

    // Known limit, pending decision: these generated wrong-output cases still
    // end Full because a bare one-word line in a non-shell fence is read as a
    // file list and ignored. Do not add to this list without a recorded
    // decision; every other wrong-output case must stay NotFull.
    const KNOWN_LIMIT_WRONG_OUTPUT_FULL: &[&str] = &[
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=None;usage=None",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=None;usage=None",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=None;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=None;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=None;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=None;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=None;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=None;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=None;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=None;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=CommandOnly;usage=None",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=CommandOnly;usage=None",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=CommandOnly;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=CommandOnly;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=CommandOnly;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=CommandOnly;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=CommandOnly;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=CommandOnly;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=CommandOnly;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=CommandOnly;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=ContentBeforeCommand;usage=None",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=ContentBeforeCommand;usage=None",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=ContentBeforeCommand;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=ContentBeforeCommand;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=ContentBeforeCommand;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=ContentBeforeCommand;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=ContentBeforeCommand;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=ContentBeforeCommand;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=ContentBeforeCommand;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=ContentBeforeCommand;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=ProjectCommandOnly;usage=None",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=ProjectCommandOnly;usage=None",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=ProjectCommandOnly;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=ProjectCommandOnly;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=ProjectCommandOnly;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=ProjectCommandOnly;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=ProjectCommandOnly;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=ProjectCommandOnly;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=ProjectCommandOnly;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=ProjectCommandOnly;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=ContentBeforeProject;usage=None",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=ContentBeforeProject;usage=None",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=ContentBeforeProject;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=ContentBeforeProject;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=ContentBeforeProject;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=ContentBeforeProject;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=ContentBeforeProject;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=ContentBeforeProject;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=ContentBeforeProject;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=ContentBeforeProject;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=CorrectContentBeforeCommand;usage=None",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=CorrectContentBeforeCommand;usage=None",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=CorrectContentBeforeCommand;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=CorrectContentBeforeCommand;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=CorrectContentBeforeCommand;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=CorrectContentBeforeCommand;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=CorrectContentBeforeCommand;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=CorrectContentBeforeCommand;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=CorrectContentBeforeCommand;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=CorrectContentBeforeCommand;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=None;usage=None",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=None;usage=None",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=None;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=None;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=None;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=None;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=None;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=None;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=None;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=None;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=CommandOnly;usage=None",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=CommandOnly;usage=None",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=CommandOnly;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=CommandOnly;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=CommandOnly;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=CommandOnly;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=CommandOnly;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=CommandOnly;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=CommandOnly;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=CommandOnly;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=ContentBeforeCommand;usage=None",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=ContentBeforeCommand;usage=None",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=ContentBeforeCommand;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=ContentBeforeCommand;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=ContentBeforeCommand;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=ContentBeforeCommand;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=ContentBeforeCommand;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=ContentBeforeCommand;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=ContentBeforeCommand;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=ContentBeforeCommand;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=ProjectCommandOnly;usage=None",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=ProjectCommandOnly;usage=None",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=ProjectCommandOnly;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=ProjectCommandOnly;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=ProjectCommandOnly;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=ProjectCommandOnly;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=ProjectCommandOnly;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=ProjectCommandOnly;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=ProjectCommandOnly;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=ProjectCommandOnly;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=ContentBeforeProject;usage=None",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=ContentBeforeProject;usage=None",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=ContentBeforeProject;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=ContentBeforeProject;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=ContentBeforeProject;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=ContentBeforeProject;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=ContentBeforeProject;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=ContentBeforeProject;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=ContentBeforeProject;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=ContentBeforeProject;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=CorrectContentBeforeCommand;usage=None",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=CorrectContentBeforeCommand;usage=None",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=CorrectContentBeforeCommand;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=CorrectContentBeforeCommand;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=CorrectContentBeforeCommand;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=CorrectContentBeforeCommand;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=CorrectContentBeforeCommand;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=CorrectContentBeforeCommand;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=CorrectContentBeforeCommand;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=CorrectContentBeforeCommand;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=None;usage=None",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=None;usage=None",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=None;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=None;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=None;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=None;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=None;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=None;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=None;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=None;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=CommandOnly;usage=None",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=CommandOnly;usage=None",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=CommandOnly;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=CommandOnly;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=CommandOnly;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=CommandOnly;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=CommandOnly;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=CommandOnly;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=CommandOnly;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=CommandOnly;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=ContentBeforeCommand;usage=None",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=ContentBeforeCommand;usage=None",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=ContentBeforeCommand;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=ContentBeforeCommand;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=ContentBeforeCommand;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=ContentBeforeCommand;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=ContentBeforeCommand;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=ContentBeforeCommand;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=ContentBeforeCommand;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=ContentBeforeCommand;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=ProjectCommandOnly;usage=None",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=ProjectCommandOnly;usage=None",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=ProjectCommandOnly;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=ProjectCommandOnly;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=ProjectCommandOnly;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=ProjectCommandOnly;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=ProjectCommandOnly;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=ProjectCommandOnly;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=ProjectCommandOnly;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=ProjectCommandOnly;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=ContentBeforeProject;usage=None",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=ContentBeforeProject;usage=None",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=ContentBeforeProject;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=ContentBeforeProject;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=ContentBeforeProject;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=ContentBeforeProject;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=ContentBeforeProject;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=ContentBeforeProject;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=ContentBeforeProject;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=ContentBeforeProject;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=CorrectContentBeforeCommand;usage=None",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=CorrectContentBeforeCommand;usage=None",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=CorrectContentBeforeCommand;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=CorrectContentBeforeCommand;usage=BashAppAAppB",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=CorrectContentBeforeCommand;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=CorrectContentBeforeCommand;usage=AppAHelp",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=CorrectContentBeforeCommand;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=CorrectContentBeforeCommand;usage=TwoBashFences",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=CorrectContentBeforeCommand;usage=ThreeFencesPipFirst",
        "sp=app;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=CorrectContentBeforeCommand;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=None;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=None;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=None;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=None;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=None;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=None;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=None;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=None;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=None;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=None;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=CommandOnly;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=CommandOnly;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=CommandOnly;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=CommandOnly;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=CommandOnly;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=CommandOnly;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=CommandOnly;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=CommandOnly;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=CommandOnly;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=CommandOnly;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=ContentBeforeCommand;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=ContentBeforeCommand;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=ContentBeforeCommand;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=ContentBeforeCommand;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=ContentBeforeCommand;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=ContentBeforeCommand;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=ContentBeforeCommand;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=ContentBeforeCommand;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=ContentBeforeCommand;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=ContentBeforeCommand;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=ProjectCommandOnly;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=ProjectCommandOnly;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=ProjectCommandOnly;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=ProjectCommandOnly;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=ProjectCommandOnly;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=ProjectCommandOnly;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=ProjectCommandOnly;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=ProjectCommandOnly;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=ProjectCommandOnly;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=ProjectCommandOnly;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=ContentBeforeProject;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=ContentBeforeProject;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=ContentBeforeProject;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=ContentBeforeProject;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=ContentBeforeProject;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=ContentBeforeProject;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=ContentBeforeProject;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=ContentBeforeProject;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=ContentBeforeProject;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=ContentBeforeProject;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=CorrectContentBeforeCommand;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=CorrectContentBeforeCommand;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=CorrectContentBeforeCommand;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=CorrectContentBeforeCommand;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=CorrectContentBeforeCommand;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=CorrectContentBeforeCommand;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=CorrectContentBeforeCommand;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=CorrectContentBeforeCommand;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=SameFence;follow=CorrectContentBeforeCommand;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=OneWrong;place=NextTextFence;follow=CorrectContentBeforeCommand;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=None;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=None;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=None;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=None;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=None;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=None;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=None;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=None;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=None;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=None;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=CommandOnly;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=CommandOnly;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=CommandOnly;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=CommandOnly;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=CommandOnly;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=CommandOnly;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=CommandOnly;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=CommandOnly;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=CommandOnly;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=CommandOnly;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=ContentBeforeCommand;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=ContentBeforeCommand;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=ContentBeforeCommand;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=ContentBeforeCommand;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=ContentBeforeCommand;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=ContentBeforeCommand;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=ContentBeforeCommand;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=ContentBeforeCommand;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=ContentBeforeCommand;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=ContentBeforeCommand;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=ProjectCommandOnly;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=ProjectCommandOnly;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=ProjectCommandOnly;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=ProjectCommandOnly;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=ProjectCommandOnly;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=ProjectCommandOnly;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=ProjectCommandOnly;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=ProjectCommandOnly;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=ProjectCommandOnly;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=ProjectCommandOnly;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=ContentBeforeProject;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=ContentBeforeProject;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=ContentBeforeProject;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=ContentBeforeProject;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=ContentBeforeProject;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=ContentBeforeProject;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=ContentBeforeProject;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=ContentBeforeProject;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=ContentBeforeProject;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=ContentBeforeProject;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=CorrectContentBeforeCommand;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=CorrectContentBeforeCommand;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=CorrectContentBeforeCommand;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=CorrectContentBeforeCommand;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=CorrectContentBeforeCommand;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=CorrectContentBeforeCommand;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=CorrectContentBeforeCommand;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=CorrectContentBeforeCommand;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=SameFence;follow=CorrectContentBeforeCommand;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=DollarWrong;place=NextTextFence;follow=CorrectContentBeforeCommand;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=None;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=None;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=None;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=None;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=None;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=None;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=None;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=None;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=None;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=None;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=CommandOnly;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=CommandOnly;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=CommandOnly;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=CommandOnly;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=CommandOnly;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=CommandOnly;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=CommandOnly;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=CommandOnly;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=CommandOnly;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=CommandOnly;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=ContentBeforeCommand;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=ContentBeforeCommand;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=ContentBeforeCommand;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=ContentBeforeCommand;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=ContentBeforeCommand;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=ContentBeforeCommand;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=ContentBeforeCommand;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=ContentBeforeCommand;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=ContentBeforeCommand;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=ContentBeforeCommand;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=ProjectCommandOnly;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=ProjectCommandOnly;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=ProjectCommandOnly;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=ProjectCommandOnly;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=ProjectCommandOnly;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=ProjectCommandOnly;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=ProjectCommandOnly;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=ProjectCommandOnly;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=ProjectCommandOnly;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=ProjectCommandOnly;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=ContentBeforeProject;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=ContentBeforeProject;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=ContentBeforeProject;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=ContentBeforeProject;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=ContentBeforeProject;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=ContentBeforeProject;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=ContentBeforeProject;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=ContentBeforeProject;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=ContentBeforeProject;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=ContentBeforeProject;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=CorrectContentBeforeCommand;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=CorrectContentBeforeCommand;usage=None",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=CorrectContentBeforeCommand;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=CorrectContentBeforeCommand;usage=BashAppAAppB",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=CorrectContentBeforeCommand;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=CorrectContentBeforeCommand;usage=AppAHelp",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=CorrectContentBeforeCommand;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=CorrectContentBeforeCommand;usage=TwoBashFences",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=SameFence;follow=CorrectContentBeforeCommand;usage=ThreeFencesPipFirst",
        "sp=./src/app/main.py;prompt=false;info=\"text\";out=NonCommandWrong;place=NextTextFence;follow=CorrectContentBeforeCommand;usage=ThreeFencesPipFirst",
    ];

    #[test]
    fn code5_exhaustive_combinatorial_reader_only() {
        let spellings = [
            CombSpelling {
                text: "app",
                one_word: true,
                readable: true,
            },
            CombSpelling {
                text: "./src/app/main.py",
                one_word: true,
                readable: false,
            },
            CombSpelling {
                text: "python3 src/app/main.py",
                one_word: false,
                readable: true,
            },
            CombSpelling {
                text: "python3 -m app.main",
                one_word: false,
                readable: true,
            },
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
        let mut known_limit_hits = Vec::new();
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
                                        "sp={};prompt={prompt};info={info:?};out={output:?};place={placement:?};follow={following:?};usage={usage:?}",
                                        spelling.text
                                    );
                                    run_comb_case(
                                        &name,
                                        &readme,
                                        expected_full,
                                        output.is_wrong_output(),
                                        KNOWN_LIMIT_WRONG_OUTPUT_FULL,
                                        &mut known_limit_hits,
                                        &mut failures,
                                    );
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
            run_comb_case(
                name,
                &readme,
                expected_full,
                !name.starts_with("M4_"),
                KNOWN_LIMIT_WRONG_OUTPUT_FULL,
                &mut known_limit_hits,
                &mut failures,
            );
        }
        assert!(
            failures.is_empty(),
            "combinatorial reader failures ({}/{}):\n{}",
            failures.len(),
            total,
            failures.join("\n")
        );
        let missing_known_limits = KNOWN_LIMIT_WRONG_OUTPUT_FULL
            .iter()
            .filter(|name| !known_limit_hits.iter().any(|hit| hit == *name))
            .copied()
            .collect::<Vec<_>>();
        assert!(
            missing_known_limits.is_empty(),
            "known-limit cases no longer produce wrong-output Full; update the explicit list:\n{}",
            missing_known_limits.join("\n")
        );
    }

    #[test]
    fn refused_console_shim_names_refusal_and_runs_nothing() {
        use crate::tools::allow_policy::{AllowTarget, install};
        use crate::tools::host_write::{TestEventsGuard, reset_for_tests};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("cli")).unwrap();
        std::fs::write(root.join("cli/main.py"), "print('legacy')\n").unwrap();
        std::fs::write(
            root.join("pyproject.toml"),
            "[project]\nname = \"demo\"\nversion = \"0.1.0\"\n\n[project.scripts]\ndemo = \"demo.main:main\"\n",
        )
        .unwrap();
        let events = root.join(".commandagent/test-events.jsonl");
        let _events = TestEventsGuard::enter(&events);
        reset_for_tests();
        let _policy = install(false, &[AllowTarget::Read]);

        let invocation = Invocation {
            entry: PathBuf::from("src/demo/main.py"),
            launch_form: LaunchForm::ConsoleScript,
            console_script: Some("demo".to_string()),
        };
        let error = observe_invocation(
            &root,
            &invocation,
            &[],
            None,
            Duration::from_secs(5),
            "case",
        )
        .unwrap_err();
        let text = error.to_string();
        assert!(
            text.contains("host write refused by --allow read"),
            "{text}"
        );
        assert!(text.contains("console shim"), "{text}");
        assert!(!root.join("evidence/console-scripts/demo").exists());
        assert!(
            !root.join("evidence/console-scripts").exists(),
            "refusal must not create the shim directory"
        );
        let events_text = std::fs::read_to_string(&events).unwrap_or_default();
        assert!(
            events_text.contains(r#""event":"host_write_suppressed""#),
            "{events_text}"
        );
        assert!(
            events_text.contains(r#""path":"evidence/console-scripts/demo""#),
            "{events_text}"
        );
        assert!(
            events_text.contains(r#""operation":"write""#),
            "{events_text}"
        );
        assert!(
            events_text.contains(r#""trigger":"console_shim""#),
            "{events_text}"
        );
        assert!(
            events_text.contains(r#""allow_scope":"read""#),
            "{events_text}"
        );
    }
}
