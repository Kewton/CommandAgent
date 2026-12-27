use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use regex::Regex;
use serde::Serialize;
use serde_json::{Value, json};

use crate::bounded_process::{self, BoundedProcessOutcomeKind};
use crate::eval_events;
use crate::minimal_loop::verifier_env;

mod observation_decode;
#[cfg(test)]
mod persistence_attribution_tests;
#[cfg(test)]
mod persistence_commit_tests;
#[cfg(test)]
mod recovery_attribution_tests;
pub(crate) mod screen_only;
#[cfg(test)]
mod start_attribution_tests;

const AVAILABILITY_TIMEOUT: Duration = Duration::from_secs(10);
const INTERACTION_TIMEOUT: Duration = Duration::from_secs(120);
const PROVISION_TIMEOUT: Duration = Duration::from_secs(180);
const PROBE_SCRIPT_NAME: &str = "browser-interaction-probe.cjs";
const MANAGED_INTERACTION_PROBE_REL: &[&str] = &[".commandagent", "tools", "interaction-probe"];
const LEGACY_MANAGED_INTERACTION_PROBE_REL: &[&str] = &[".anvil", "tools", "interaction-probe"];
pub const INTERACTION_PROBE_SETUP_REMEDIATION: &str = "run /setup-interaction-probe (or commandagent --setup-interaction-probe) to enable interaction release checks";
const PLAYWRIGHT_BROWSER_BINARIES_REMEDIATION: &str = INTERACTION_PROBE_SETUP_REMEDIATION;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeAvailability {
    Available(PlaywrightResolution),
    Unavailable(String),
}

impl ProbeAvailability {
    pub fn unavailable_reason(&self) -> Option<&str> {
        match self {
            Self::Available(_) => None,
            Self::Unavailable(reason) => Some(reason),
        }
    }

    fn resolution(&self) -> Option<&PlaywrightResolution> {
        match self {
            Self::Available(resolution) => Some(resolution),
            Self::Unavailable(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlaywrightResolution {
    pub module_path: String,
    pub module_dir: String,
    pub node_path: Option<String>,
    pub location: String,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InteractionProbeSetupReport {
    pub tool_dir: PathBuf,
    pub resolution: PlaywrightResolution,
    pub installed: bool,
    pub log_paths: Vec<PathBuf>,
}

impl InteractionProbeSetupReport {
    pub fn summary_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if self.installed {
            lines.push(format!(
                "interaction probe setup: installed managed Playwright in {}",
                self.tool_dir.display()
            ));
        } else {
            lines.push(format!(
                "interaction probe setup: managed Playwright already available in {}",
                self.tool_dir.display()
            ));
        }
        lines.push(format!(
            "probe ready: playwright {} ({})",
            self.resolution.version, self.resolution.location
        ));
        lines
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InteractionProbeCandidateEvidence {
    pub rank: usize,
    pub index: usize,
    pub text_excerpt: String,
    pub changed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CanvasSnapshotEvidence {
    pub name: String,
    pub canvas_count: usize,
    pub canvas_blank: Option<bool>,
    pub blank_canvas_count: usize,
    pub pixel_hashes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SurfaceFitEvidence {
    pub surface: String,
    pub fits_viewport: bool,
    pub overflow_top_px: i64,
    pub overflow_right_px: i64,
    pub overflow_bottom_px: i64,
    pub overflow_left_px: i64,
    pub viewport_width_px: i64,
    pub viewport_height_px: i64,
    pub rect_width_px: i64,
    pub rect_height_px: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HttpMutationObservation {
    pub method: String,
    pub status: i64,
    pub ok: bool,
    pub url: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
pub struct BrowserInteractionProbeOptions {
    pub persistence_required: bool,
    pub text_entry_required: bool,
    pub token_echo_required: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BrowserInteractionObservation {
    pub ok: bool,
    pub status: String,
    pub url: String,
    pub evidence_path: PathBuf,
    pub script_path: PathBuf,
    pub steps: Vec<String>,
    pub before_marker: String,
    pub after_marker: String,
    pub input_before_marker: String,
    pub input_after_marker: String,
    pub recovery_before_marker: String,
    pub recovery_after_marker: String,
    pub recovery_control: String,
    pub input_state_changed: bool,
    pub input_contract_state_changed: bool,
    pub input_state_evaluated_after_start: bool,
    pub probe_mode: String,
    pub contract_hook_status: String,
    pub candidate_table: Vec<InteractionProbeCandidateEvidence>,
    pub input_dispatches: Vec<String>,
    pub canvas_snapshots: Vec<CanvasSnapshotEvidence>,
    pub canvas_blank_before_start: Option<bool>,
    pub canvas_blank_after_start: Option<bool>,
    pub canvas_blank_after_inputs: Option<bool>,
    pub canvas_not_redrawn_after_start: bool,
    pub state_dimensions_changed: Vec<String>,
    pub surface_fit: Option<SurfaceFitEvidence>,
    pub restart_hook_reachable_after_start: bool,
    pub restart_hook_count_after_start: usize,
    pub persistence_after_reload: String,
    pub persistence_after_reload_reason: String,
    pub persistence_changed_dimensions: Vec<String>,
    pub persistence_before_reload_marker: String,
    pub persistence_after_reload_marker: String,
    pub action_hooks: Vec<String>,
    pub text_entry: String,
    pub text_entry_target: String,
    pub typed_token: String,
    pub token_echoed: bool,
    pub echo_latency_ms: Option<u64>,
    pub token_echoed_after_reload: bool,
    pub token_echo_after_reload_latency_ms: Option<u64>,
    pub text_input_state_change: bool,
    pub primary_transition_observed: bool,
    pub start_control_found: bool,
    pub informational_failure_kinds: Vec<String>,
    pub http_mutation_observations: Vec<HttpMutationObservation>,
    pub recovery_transition_observed: bool,
    pub recovery_transition_not_observed: bool,
    pub failure_kind: String,
    pub stage: String,
    pub error: String,
    pub remediation: String,
    pub duration_ms: u128,
    pub output_excerpt: String,
    pub stdout_excerpt: String,
    pub stderr_excerpt: String,
    pub raw_stdout_excerpt: String,
    pub child_spawned: bool,
    pub child_reaped: bool,
    pub playwright_resolution: Option<PlaywrightResolution>,
    pub server_http_status: Option<i64>,
    pub server_http_error: String,
    pub navigation_failure_kind: String,
    pub cold_start_ms: Option<u64>,
    pub measured_navigation_ms: Option<u64>,
    pub has_canvas: Option<bool>,
    pub interactive_control_count: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StaticHtmlProbeSelection {
    pub probe_mode: String,
    pub contract_hook_status: String,
    pub primary_present: bool,
    pub primary_text_excerpt: String,
    pub restart_present: bool,
    pub restart_text_excerpt: String,
    pub state_count: usize,
    pub valid_state_count: usize,
    pub invalid_state_count: usize,
    pub candidate_table: Vec<StaticHtmlProbeCandidate>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StaticHtmlProbeCandidate {
    pub rank: usize,
    pub index: usize,
    pub text_excerpt: String,
    pub text_bucket: usize,
    pub area: i64,
    pub centrality_milli: i64,
    pub contract_primary: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InteractionProbeOutcome {
    Unavailable(String),
    Observation(Box<BrowserInteractionObservation>),
}

impl InteractionProbeOutcome {
    pub fn observation(&self) -> Option<&BrowserInteractionObservation> {
        match self {
            Self::Observation(observation) => Some(observation),
            Self::Unavailable(_) => None,
        }
    }
}

pub fn playwright_availability(root: &Path) -> ProbeAvailability {
    #[cfg(test)]
    if let Some(availability) = load_test_availability_override(root) {
        return availability;
    }
    #[cfg(test)]
    {
        let _ = root;
        ProbeAvailability::Unavailable("playwright_not_installed".to_string())
    }
    #[cfg(not(test))]
    {
        playwright_availability_from_command(root)
    }
}

#[cfg(not(test))]
fn playwright_availability_from_command(root: &Path) -> ProbeAvailability {
    playwright_availability_from_programs_with_home(
        root,
        OsStr::new("node"),
        OsStr::new("npm"),
        crate::env_compat::var_os("COMMANDAGENT_PLAYWRIGHT_DIR").map(PathBuf::from),
        Some(&home_dir()),
    )
}

#[cfg(test)]
fn playwright_availability_from_programs(
    root: &Path,
    node_program: &OsStr,
    npm_program: &OsStr,
    configured_tool_dir: Option<PathBuf>,
) -> ProbeAvailability {
    playwright_availability_from_programs_with_home(
        root,
        node_program,
        npm_program,
        configured_tool_dir,
        Some(&home_dir()),
    )
}

fn playwright_availability_from_programs_with_home(
    root: &Path,
    node_program: &OsStr,
    npm_program: &OsStr,
    configured_tool_dir: Option<PathBuf>,
    home: Option<&Path>,
) -> ProbeAvailability {
    if let Some(resolution) = resolve_playwright_module(root, node_program, None, "workspace_root")
    {
        return ProbeAvailability::Available(resolution);
    }
    if let Some(home) = home {
        for node_modules in [
            managed_interaction_probe_node_modules_dir(home),
            legacy_managed_interaction_probe_tool_dir(home).join("node_modules"),
        ] {
            if let Some(resolution) = resolve_playwright_module(
                root,
                node_program,
                Some(&node_modules),
                "managed_interaction_probe",
            ) {
                return ProbeAvailability::Available(resolution);
            }
        }
    }
    if let Some(global_root) = npm_global_root(root, npm_program)
        && let Some(resolution) =
            resolve_playwright_module(root, node_program, Some(&global_root), "npm_global")
    {
        return ProbeAvailability::Available(resolution);
    }
    if let Some(tool_dir) = configured_tool_dir
        && let Some(resolution) = resolve_playwright_module(
            root,
            node_program,
            Some(&tool_dir),
            "COMMANDAGENT_PLAYWRIGHT_DIR",
        )
    {
        return ProbeAvailability::Available(resolution);
    }
    ProbeAvailability::Unavailable("playwright_not_installed".to_string())
}

pub fn setup_interaction_probe() -> anyhow::Result<InteractionProbeSetupReport> {
    setup_interaction_probe_with_progress(|_| {})
}

pub fn setup_interaction_probe_with_stdout_progress() -> anyhow::Result<InteractionProbeSetupReport>
{
    setup_interaction_probe_with_progress(|line| println!("{line}"))
}

fn setup_interaction_probe_with_progress(
    progress: impl FnMut(&str),
) -> anyhow::Result<InteractionProbeSetupReport> {
    setup_interaction_probe_with_programs(
        Path::new("."),
        OsStr::new("node"),
        OsStr::new("npm"),
        OsStr::new("npx"),
        &home_dir(),
        PROVISION_TIMEOUT,
        progress,
    )
}

fn setup_interaction_probe_with_programs(
    root: &Path,
    node_program: &OsStr,
    npm_program: &OsStr,
    npx_program: &OsStr,
    home: &Path,
    timeout: Duration,
    mut progress: impl FnMut(&str),
) -> anyhow::Result<InteractionProbeSetupReport> {
    let tool_dir = managed_interaction_probe_tool_dir(home);
    std::fs::create_dir_all(&tool_dir)
        .with_context(|| format!("failed to create {}", tool_dir.display()))?;
    progress(&format!(
        "interaction probe setup: using {}",
        tool_dir.display()
    ));

    if let Some(resolution) =
        resolve_managed_playwright_module(&tool_dir, node_program, "managed_interaction_probe")
    {
        progress(&format!(
            "interaction probe setup: existing playwright {} resolved from {}",
            resolution.version, resolution.location
        ));
        return Ok(InteractionProbeSetupReport {
            tool_dir,
            resolution,
            installed: false,
            log_paths: Vec::new(),
        });
    }

    ensure_managed_package_json(&tool_dir)?;
    let log_dir = tool_dir.join("logs");
    std::fs::create_dir_all(&log_dir)
        .with_context(|| format!("failed to create {}", log_dir.display()))?;

    let npm_log = log_dir.join("npm-install-playwright.log");
    progress("interaction probe setup: npm install playwright");
    run_setup_command(
        root,
        &tool_dir,
        npm_program,
        &["install", "playwright"],
        &npm_log,
        timeout,
    )?;

    let npx_log = log_dir.join("npx-playwright-install-chromium.log");
    progress("interaction probe setup: npx playwright install chromium");
    run_setup_command(
        root,
        &tool_dir,
        npx_program,
        &["playwright", "install", "chromium"],
        &npx_log,
        timeout,
    )?;

    let resolution =
        resolve_managed_playwright_module(&tool_dir, node_program, "managed_interaction_probe")
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "managed interaction probe setup completed but playwright could not be resolved from {}",
                    managed_interaction_probe_node_modules_dir(home).display()
                )
            })?;
    Ok(InteractionProbeSetupReport {
        tool_dir,
        resolution,
        installed: true,
        log_paths: vec![
            npm_log.with_extension("out"),
            npm_log.with_extension("err"),
            npx_log.with_extension("out"),
            npx_log.with_extension("err"),
        ],
    })
}

fn node_program_for_root(root: &Path) -> OsString {
    #[cfg(test)]
    if let Some(path) = load_test_node_program_override(root) {
        return path.into_os_string();
    }
    let _ = root;
    OsString::from("node")
}

fn resolve_playwright_module(
    root: &Path,
    node_program: &OsStr,
    node_path: Option<&Path>,
    location: &str,
) -> Option<PlaywrightResolution> {
    let output = run_command_stdout(
        verifier_env::normalized_command_at_root(node_program, root)
            .arg("-e")
            .arg(
                "const path=require.resolve('playwright');\
const version=require('playwright/package.json').version||'unknown';\
console.log(JSON.stringify({path,version}));",
            )
            .current_dir(root)
            .stdin(Stdio::null())
            .envs(node_path_env(node_path)),
    )?;
    let line = output.lines().find(|line| !line.trim().is_empty())?.trim();
    let (module_path, version) = match serde_json::from_str::<Value>(line) {
        Ok(value) => (
            value.get("path")?.as_str()?.to_string(),
            value
                .get("version")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string(),
        ),
        Err(_) => (line.to_string(), "unknown".to_string()),
    };
    let module_dir = Path::new(&module_path)
        .parent()
        .map(|path| path.display().to_string())
        .unwrap_or_default();
    Some(PlaywrightResolution {
        module_path,
        module_dir,
        node_path: node_path.map(|path| path.display().to_string()),
        location: location.to_string(),
        version,
    })
}

fn resolve_managed_playwright_module(
    tool_dir: &Path,
    node_program: &OsStr,
    location: &str,
) -> Option<PlaywrightResolution> {
    resolve_playwright_module(
        tool_dir,
        node_program,
        Some(&tool_dir.join("node_modules")),
        location,
    )
}

fn managed_interaction_probe_tool_dir(home: &Path) -> PathBuf {
    MANAGED_INTERACTION_PROBE_REL
        .iter()
        .fold(home.to_path_buf(), |path, part| path.join(part))
}

fn legacy_managed_interaction_probe_tool_dir(home: &Path) -> PathBuf {
    LEGACY_MANAGED_INTERACTION_PROBE_REL
        .iter()
        .fold(home.to_path_buf(), |path, part| path.join(part))
}

fn managed_interaction_probe_node_modules_dir(home: &Path) -> PathBuf {
    managed_interaction_probe_tool_dir(home).join("node_modules")
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn ensure_managed_package_json(tool_dir: &Path) -> anyhow::Result<()> {
    let path = tool_dir.join("package.json");
    if path.is_file() {
        return Ok(());
    }
    std::fs::write(
        &path,
        "{\n  \"private\": true,\n  \"description\": \"CommandAgent managed interaction probe tools\"\n}\n",
    )
    .with_context(|| format!("failed to write {}", path.display()))
}

pub(crate) fn run_setup_command(
    root: &Path,
    cwd: &Path,
    program: &OsStr,
    args: &[&str],
    log_path: &Path,
    timeout: Duration,
) -> anyhow::Result<()> {
    let stdout_path = log_path.with_extension("out");
    let stderr_path = log_path.with_extension("err");
    let stdout = std::fs::File::create(&stdout_path)
        .with_context(|| format!("failed to create {}", stdout_path.display()))?;
    let stderr = std::fs::File::create(&stderr_path)
        .with_context(|| format!("failed to create {}", stderr_path.display()))?;
    let mut command = verifier_env::normalized_command_at_root(program, root);
    command
        .args(args)
        .current_dir(cwd)
        .envs(playwright_browsers_path_env())
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr));
    let output = bounded_process::run_with_timeout(&mut command, timeout)
        .with_context(|| format!("failed to spawn {}", program.to_string_lossy()))?;
    if output.kind == BoundedProcessOutcomeKind::TimedOut {
        bail!(
            "command timed out after {} ms: {} {}\n{}",
            timeout.as_millis(),
            program.to_string_lossy(),
            args.join(" "),
            setup_command_excerpt(&stdout_path, &stderr_path)
        );
    }
    if !output.success() {
        bail!(
            "command failed: {} {}\n{}",
            program.to_string_lossy(),
            args.join(" "),
            setup_command_excerpt(&stdout_path, &stderr_path)
        );
    }
    Ok(())
}

fn setup_command_excerpt(stdout_path: &Path, stderr_path: &Path) -> String {
    let stdout = std::fs::read_to_string(stdout_path).unwrap_or_default();
    let stderr = std::fs::read_to_string(stderr_path).unwrap_or_default();
    eval_events::body_snippet(format!("{stdout}\n{stderr}").trim())
}

fn npm_global_root(root: &Path, npm_program: &OsStr) -> Option<PathBuf> {
    let output = run_command_stdout(
        verifier_env::normalized_command_at_root(npm_program, root)
            .args(["root", "-g"])
            .current_dir(root)
            .stdin(Stdio::null()),
    )?;
    output
        .lines()
        .find(|line| !line.trim().is_empty())
        .map(|line| PathBuf::from(line.trim()))
}

fn node_path_env(node_path: Option<&Path>) -> Vec<(&'static str, OsString)> {
    node_path
        .map(|path| vec![("NODE_PATH", path.as_os_str().to_os_string())])
        .unwrap_or_default()
}

fn probe_node_path_env(
    root: &Path,
    resolution: &PlaywrightResolution,
) -> Vec<(&'static str, OsString)> {
    if let Some(node_path) = resolution.node_path.as_deref() {
        return node_path_env(Some(Path::new(node_path)));
    }
    let module_path = Path::new(&resolution.module_path);
    let package_dir = module_path.parent().unwrap_or(module_path);
    let node_modules = package_dir
        .ancestors()
        .find(|ancestor| {
            ancestor
                .file_name()
                .is_some_and(|name| name == "node_modules")
        })
        .map(Path::to_path_buf)
        .or_else(|| {
            let local = root.join("node_modules");
            local.is_dir().then_some(local)
        });
    node_path_env(node_modules.as_deref())
}

/// Forward the parent's `PLAYWRIGHT_BROWSERS_PATH` (a directory, not a secret)
/// so Playwright looks where the user installed the browsers.
pub(crate) fn playwright_browsers_path_env() -> Vec<(&'static str, OsString)> {
    std::env::var_os("PLAYWRIGHT_BROWSERS_PATH")
        .map(|path| vec![("PLAYWRIGHT_BROWSERS_PATH", path)])
        .unwrap_or_default()
}

fn run_command_stdout(command: &mut std::process::Command) -> Option<String> {
    command.stdout(Stdio::piped()).stderr(Stdio::null());
    let output = match bounded_process::run_with_timeout(command, AVAILABILITY_TIMEOUT) {
        Ok(output) => output,
        Err(_) => return None,
    };
    if output.kind == BoundedProcessOutcomeKind::Exited && output.success() {
        Some(String::from_utf8_lossy(&output.stdout).to_string())
    } else {
        None
    }
}

pub fn browser_interaction_evidence_path(root: &Path) -> PathBuf {
    crate::runtime_paths::evidence_dir(root).join("browser-interaction.json")
}

pub fn probe_browser_interaction_against_running_server(
    root: &Path,
    port: u16,
    run_dir: &Path,
    evidence_path: &Path,
    timeout: Duration,
) -> InteractionProbeOutcome {
    probe_browser_interaction_against_running_server_with_options(
        root,
        port,
        run_dir,
        evidence_path,
        timeout,
        BrowserInteractionProbeOptions::default(),
    )
}

pub fn probe_browser_interaction_against_running_server_with_options(
    root: &Path,
    port: u16,
    run_dir: &Path,
    evidence_path: &Path,
    timeout: Duration,
    options: BrowserInteractionProbeOptions,
) -> InteractionProbeOutcome {
    let availability = playwright_availability(root);
    let Some(resolution) = availability.resolution().cloned() else {
        let ProbeAvailability::Unavailable(reason) = availability else {
            unreachable!("availability without resolution must be unavailable");
        };
        return InteractionProbeOutcome::Unavailable(reason);
    };
    let screen_only = screen_only::active();
    let effective_evidence_path = screen_only::effective_evidence_path(screen_only, evidence_path);
    let script_display_path = run_dir.join(PROBE_SCRIPT_NAME);
    #[cfg(test)]
    if let Some(value) = load_test_result_override(root) {
        let observation = observation_from_value(
            &effective_evidence_path,
            &script_display_path,
            &format!("http://127.0.0.1:{port}/"),
            value.clone(),
            Instant::now(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            false,
            true,
            Some(resolution.clone()),
        );
        screen_only::write_probe_result(root, screen_only, evidence_path, &value, &observation);
        return InteractionProbeOutcome::Observation(Box::new(observation));
    }

    let started = Instant::now();
    let timeout = if timeout.is_zero() {
        INTERACTION_TIMEOUT
    } else {
        timeout.min(INTERACTION_TIMEOUT)
    };
    let private_dir = match tempfile::Builder::new()
        .prefix("commandagent-interaction-probe-")
        .tempdir()
    {
        Ok(dir) => dir,
        Err(_) => {
            let observation = failure_observation(
                root,
                evidence_path,
                &script_display_path,
                port,
                started,
                "probe_script_write_failed",
                "probe private temp directory unavailable",
                "",
                "",
                "",
                "",
                false,
                true,
                Some(resolution.clone()),
            );
            return InteractionProbeOutcome::Observation(Box::new(observation));
        }
    };
    let script_path = private_dir.path().join(PROBE_SCRIPT_NAME);
    let output_path = private_dir.path().join("probe-output.json");
    if write_probe_script(&script_path).is_err() {
        let observation = failure_observation(
            root,
            evidence_path,
            &script_display_path,
            port,
            started,
            "probe_script_write_failed",
            "probe script write failed",
            "",
            "",
            "",
            "",
            false,
            true,
            Some(resolution.clone()),
        );
        return InteractionProbeOutcome::Observation(Box::new(observation));
    }

    let url = format!("http://127.0.0.1:{port}/");
    let node_program = node_program_for_root(root);
    let probe_options = screen_only::probe_options(screen_only, options);
    let mut command = verifier_env::normalized_command_at_root(&node_program, root);
    command
        .arg(&script_path)
        .arg(&url)
        .arg(&output_path)
        .arg(probe_options.to_string())
        .current_dir(root)
        .envs(probe_node_path_env(root, &resolution))
        .envs(playwright_browsers_path_env())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = match bounded_process::spawn_child(&mut command) {
        Ok(child) => child,
        Err(err) => {
            let observation = failure_observation(
                root,
                evidence_path,
                &script_display_path,
                port,
                started,
                "probe_spawn_failed",
                &sanitize_temp_text(&err.to_string(), private_dir.path()),
                "",
                "",
                "",
                "",
                false,
                true,
                Some(resolution.clone()),
            );
            return InteractionProbeOutcome::Observation(Box::new(observation));
        }
    };
    let output = match bounded_process::wait_with_timeout(child, timeout) {
        Ok(output) => output,
        Err(err) => {
            let observation = failure_observation(
                root,
                evidence_path,
                &script_display_path,
                port,
                started,
                "probe_status_unreadable",
                &sanitize_temp_text(&err.to_string(), private_dir.path()),
                "",
                "",
                "",
                "",
                true,
                false,
                Some(resolution.clone()),
            );
            return InteractionProbeOutcome::Observation(Box::new(observation));
        }
    };
    let logs = interaction_stdio_from_output(&output.stdout, &output.stderr)
        .redact_temp_path(private_dir.path());
    if output.kind == BoundedProcessOutcomeKind::TimedOut {
        let observation = failure_observation(
            root,
            evidence_path,
            &script_display_path,
            port,
            started,
            "probe_timeout",
            &logs.output_excerpt,
            &logs.stdout_raw,
            &logs.stdout_excerpt,
            &logs.stderr_excerpt,
            &logs.raw_stdout_excerpt,
            true,
            true,
            Some(resolution.clone()),
        );
        return InteractionProbeOutcome::Observation(Box::new(observation));
    }
    if output.success() {
        let value = read_interaction_value(&output_path).unwrap_or_else(|| {
            interaction_failure_json(
                &url,
                "probe_evidence_missing",
                &logs.output_excerpt,
                started.elapsed().as_millis(),
            )
        });
        let observation = observation_from_value(
            &effective_evidence_path,
            &script_display_path,
            &url,
            value.clone(),
            started,
            logs.output_excerpt,
            logs.stdout_excerpt,
            logs.stderr_excerpt,
            String::new(),
            true,
            true,
            Some(resolution.clone()),
        );
        screen_only::after_probe_result(root, screen_only, evidence_path, &value, &observation);
        return InteractionProbeOutcome::Observation(Box::new(observation));
    }
    if let Some(value) = read_interaction_value(&output_path) {
        let value = merge_script_stdout_failure_value(value, &logs);
        let value =
            fail_ok_evidence_after_nonzero_exit(value, output.status.and_then(|s| s.code()));
        let observation = observation_from_value(
            &effective_evidence_path,
            &script_display_path,
            &url,
            value.clone(),
            started,
            logs.output_excerpt,
            logs.stdout_excerpt,
            logs.stderr_excerpt,
            String::new(),
            true,
            true,
            Some(resolution.clone()),
        );
        screen_only::after_probe_result(root, screen_only, evidence_path, &value, &observation);
        return InteractionProbeOutcome::Observation(Box::new(observation));
    }
    let observation = failure_observation(
        root,
        evidence_path,
        &script_display_path,
        port,
        started,
        "probe_command_failed",
        &logs.output_excerpt,
        &logs.stdout_raw,
        &logs.stdout_excerpt,
        &logs.stderr_excerpt,
        &logs.raw_stdout_excerpt,
        true,
        true,
        Some(resolution.clone()),
    );
    InteractionProbeOutcome::Observation(Box::new(observation))
}

pub fn static_html_probe_selection(html: &str) -> StaticHtmlProbeSelection {
    let elements = static_probe_elements(html);
    let primary = elements
        .iter()
        .find(|element| element.attr("data-anvil-action") == Some("primary"));
    let restart = elements
        .iter()
        .find(|element| element.attr("data-anvil-action") == Some("restart"));
    let state_values = static_data_anvil_state_values(html);
    let valid_state_count = state_values
        .iter()
        .filter(|value| serde_json::from_str::<Value>(value).is_ok())
        .count();
    let invalid_state_count = state_values.len().saturating_sub(valid_state_count);
    let primary_present = primary.is_some();
    let state_present = !state_values.is_empty();
    let usable = primary_present && valid_state_count > 0;
    let contract_hook_status = if usable {
        "usable"
    } else if !primary_present {
        "primary_missing"
    } else if !state_present {
        "state_missing"
    } else {
        "state_invalid"
    }
    .to_string();
    let probe_mode = if usable { "contract" } else { "heuristic" }.to_string();
    let mut candidates = elements
        .iter()
        .enumerate()
        .filter(|(_, element)| element.is_control() && element.visible())
        .map(|(index, element)| {
            let text = element.text_excerpt();
            StaticHtmlProbeCandidate {
                rank: 0,
                index,
                text_bucket: usize::from(text.len() >= 2),
                text_excerpt: text,
                area: element.area(),
                centrality_milli: element.centrality_milli(),
                contract_primary: element.attr("data-anvil-action") == Some("primary"),
            }
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|a, b| {
        b.text_bucket
            .cmp(&a.text_bucket)
            .then_with(|| b.area.cmp(&a.area))
            .then_with(|| b.centrality_milli.cmp(&a.centrality_milli))
            .then_with(|| a.index.cmp(&b.index))
    });
    candidates.truncate(4);
    for (rank, candidate) in candidates.iter_mut().enumerate() {
        candidate.rank = rank + 1;
    }
    StaticHtmlProbeSelection {
        probe_mode,
        contract_hook_status,
        primary_present,
        primary_text_excerpt: primary
            .map(StaticProbeElement::text_excerpt)
            .unwrap_or_default(),
        restart_present: restart.is_some(),
        restart_text_excerpt: restart
            .map(StaticProbeElement::text_excerpt)
            .unwrap_or_default(),
        state_count: state_values.len(),
        valid_state_count,
        invalid_state_count,
        candidate_table: candidates,
    }
}

#[derive(Debug, Clone)]
struct StaticProbeElement {
    tag: String,
    attrs: Vec<(String, String)>,
    inner: String,
}

impl StaticProbeElement {
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    fn is_control(&self) -> bool {
        self.tag.eq_ignore_ascii_case("button")
            || self.attr("role").is_some_and(|role| role == "button")
    }

    fn visible(&self) -> bool {
        if self.attr("hidden").is_some() {
            return false;
        }
        let style = self.attr("style").unwrap_or("").to_ascii_lowercase();
        !style.contains("display:none")
            && !style.contains("display: none")
            && !style.contains("visibility:hidden")
            && !style.contains("visibility: hidden")
            && !style.contains("opacity:0")
            && !style.contains("opacity: 0")
    }

    fn text_excerpt(&self) -> String {
        let text = self
            .attr("aria-label")
            .or_else(|| self.attr("title"))
            .filter(|value| !value.trim().is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| strip_html_tags_static(&self.inner));
        collapse_whitespace_static(&decode_common_html_entities(&text))
            .chars()
            .take(80)
            .collect()
    }

    fn area(&self) -> i64 {
        self.attr("data-anvil-probe-area")
            .and_then(|value| value.parse::<i64>().ok())
            .or_else(|| style_dimension_product(self.attr("style").unwrap_or("")))
            .unwrap_or_else(|| {
                let width = self
                    .attr("width")
                    .and_then(|value| value.parse::<i64>().ok())
                    .unwrap_or(0);
                let height = self
                    .attr("height")
                    .and_then(|value| value.parse::<i64>().ok())
                    .unwrap_or(0);
                if width > 0 && height > 0 {
                    width * height
                } else {
                    let text_len = self.text_excerpt().len() as i64;
                    (text_len.max(1) * 120).max(1)
                }
            })
    }

    fn centrality_milli(&self) -> i64 {
        self.attr("data-anvil-probe-centrality")
            .and_then(|value| value.parse::<i64>().ok())
            .unwrap_or(500)
    }
}

fn static_probe_elements(html: &str) -> Vec<StaticProbeElement> {
    let mut elements = Vec::new();
    collect_static_elements(
        html,
        Regex::new(r#"(?is)<button\b([^>]*)>(.*?)</\s*button\s*>"#)
            .expect("valid static button regex"),
        "button",
        &mut elements,
    );
    collect_static_elements(
        html,
        Regex::new(
            r#"(?is)<([a-z][a-z0-9-]*)\b([^>]*(?:\brole\s*=\s*["']?button["']?|\bdata-anvil-action\s*=)[^>]*)>(.*?)</\s*[a-z][a-z0-9-]*\s*>"#,
        )
        .expect("valid static role/action regex"),
        "",
        &mut elements,
    );
    elements.sort_by_key(|(offset, _)| *offset);
    let mut out = Vec::new();
    for (_, element) in elements {
        if !out.iter().any(|existing: &StaticProbeElement| {
            existing.tag == element.tag
                && existing.inner == element.inner
                && existing.attrs == element.attrs
        }) {
            out.push(element);
        }
    }
    out
}

fn collect_static_elements(
    html: &str,
    re: Regex,
    fixed_tag: &str,
    out: &mut Vec<(usize, StaticProbeElement)>,
) {
    for captures in re.captures_iter(html) {
        let Some(whole) = captures.get(0) else {
            continue;
        };
        let (tag, attrs, inner) = if fixed_tag.is_empty() {
            (
                captures.get(1).map_or("", |m| m.as_str()),
                captures.get(2).map_or("", |m| m.as_str()),
                captures.get(3).map_or("", |m| m.as_str()),
            )
        } else {
            (
                fixed_tag,
                captures.get(1).map_or("", |m| m.as_str()),
                captures.get(2).map_or("", |m| m.as_str()),
            )
        };
        out.push((
            whole.start(),
            StaticProbeElement {
                tag: tag.to_ascii_lowercase(),
                attrs: parse_static_attrs(attrs),
                inner: inner.to_string(),
            },
        ));
    }
}

fn static_data_anvil_state_values(html: &str) -> Vec<String> {
    let tag_re = Regex::new(r#"(?is)<[a-z][a-z0-9-]*\b([^>]*\bdata-anvil-state\s*=)[^>]*>"#)
        .expect("valid static state tag regex");
    tag_re
        .captures_iter(html)
        .filter_map(|captures| {
            let attrs = captures.get(0).map_or("", |m| m.as_str());
            parse_static_attrs(attrs)
                .into_iter()
                .find(|(key, _)| key == "data-anvil-state")
                .map(|(_, value)| decode_common_html_entities(&value))
        })
        .collect()
}

fn parse_static_attrs(raw: &str) -> Vec<(String, String)> {
    let attr_re =
        Regex::new(r#"(?is)([a-z_:][-a-z0-9_:.]*)\s*(?:=\s*("([^"]*)"|'([^']*)'|([^\s"'>]+)))?"#)
            .expect("valid html attribute regex");
    attr_re
        .captures_iter(raw)
        .filter_map(|captures| {
            let key = captures.get(1)?.as_str().to_ascii_lowercase();
            let value = captures
                .get(3)
                .or_else(|| captures.get(4))
                .or_else(|| captures.get(5))
                .map_or("", |m| m.as_str())
                .to_string();
            Some((key, value))
        })
        .collect()
}

fn style_dimension_product(style: &str) -> Option<i64> {
    let width = style_dimension(style, "width")?;
    let height = style_dimension(style, "height")?;
    Some(width * height)
}

fn style_dimension(style: &str, name: &str) -> Option<i64> {
    let pattern = format!(r#"(?i)\b{}\s*:\s*([0-9]+)px\b"#, regex::escape(name));
    Regex::new(&pattern)
        .ok()?
        .captures(style)?
        .get(1)?
        .as_str()
        .parse::<i64>()
        .ok()
}

fn strip_html_tags_static(text: &str) -> String {
    let tag_re = Regex::new(r#"(?is)<[^>]+>"#).expect("valid html tag regex");
    tag_re.replace_all(text, " ").to_string()
}

fn collapse_whitespace_static(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn decode_common_html_entities(text: &str) -> String {
    text.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}

fn write_probe_script(path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, interaction_probe_script())
}

fn interaction_probe_script() -> &'static str {
    concat!(
        include_str!("assets/interaction_probe/persistence_commit.js"),
        include_str!("assets/interaction_probe.js")
    )
}

#[derive(Debug, Clone, Default)]
struct InteractionStdio {
    output_excerpt: String,
    stdout_raw: String,
    stdout_excerpt: String,
    stderr_excerpt: String,
    raw_stdout_excerpt: String,
}

impl InteractionStdio {
    fn redact_temp_path(mut self, private_dir: &Path) -> Self {
        let temp = private_dir.to_string_lossy().to_string();
        for field in [
            &mut self.output_excerpt,
            &mut self.stdout_raw,
            &mut self.stdout_excerpt,
            &mut self.stderr_excerpt,
            &mut self.raw_stdout_excerpt,
        ] {
            *field = field.replace(&temp, "<probe-temp>");
        }
        self
    }
}

fn sanitize_temp_text(text: &str, private_dir: &Path) -> String {
    text.replace(&private_dir.to_string_lossy().to_string(), "<probe-temp>")
}

fn interaction_stdio_from_output(stdout: &[u8], stderr: &[u8]) -> InteractionStdio {
    let stdout = String::from_utf8_lossy(stdout).to_string();
    let stderr = String::from_utf8_lossy(stderr).to_string();
    let stdout_trimmed = stdout.trim();
    let stderr_tail = last_lines(&stderr, 20);
    InteractionStdio {
        output_excerpt: eval_events::body_snippet(format!("{stdout}\n{stderr}").trim()),
        stdout_raw: stdout.clone(),
        stdout_excerpt: eval_events::body_snippet(stdout_trimmed),
        stderr_excerpt: eval_events::body_snippet(stderr_tail.trim()),
        raw_stdout_excerpt: if stdout_failure_json(&stdout).is_some() {
            String::new()
        } else {
            eval_events::body_snippet(stdout_trimmed)
        },
    }
}

fn last_lines(text: &str, max_lines: usize) -> String {
    let mut lines = text.lines().rev().take(max_lines).collect::<Vec<_>>();
    lines.reverse();
    lines.join("\n")
}

fn stdout_failure_json(stdout: &str) -> Option<Value> {
    stdout
        .lines()
        .rev()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .find_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(Value::is_object)
}

fn merge_script_stdout_failure_value(mut value: Value, logs: &InteractionStdio) -> Value {
    if let Some(stdout_value) = stdout_failure_json(&logs.stdout_raw) {
        for key in [
            "error",
            "stage",
            "before_marker",
            "after_marker",
            "input_before_marker",
            "input_after_marker",
            "recovery_before_marker",
            "recovery_after_marker",
            "recovery_control",
            "start_transition",
            "start_control_found",
            "primary_start_transition",
            "primary_start_transition_missing",
            "input_contract_state_change",
            "input_state_evaluated_after_start",
            "probe_mode",
            "contract_hook_status",
            "contract_hooks",
            "candidate_table",
            "input_dispatches",
            "canvas_snapshots",
            "canvas_blank_before_start",
            "canvas_blank_after_start",
            "canvas_blank_after_inputs",
            "canvas_not_redrawn_after_start",
            "state_dimensions_changed",
            "surface_fit",
            "restart_hook_reachable_after_start",
            "restart_hook_count_after_start",
            "persistence_after_reload",
            "persistence_changed_dimensions",
            "persistence_before_reload_marker",
            "persistence_after_reload_marker",
            "action_hooks",
            "text_entry",
            "text_entry_target",
            "typed_token",
            "token_echoed",
            "echo_latency_ms",
            "token_echoed_after_reload",
            "token_echo_after_reload_latency_ms",
            "text_input_state_change",
            "cold_start_ms",
            "measured_navigation_ms",
            "warmup_attempts",
            "informational_failure_kinds",
            "failure_kind",
            "navigation_failure_kind",
            "server_http_status",
            "server_http_error",
            "server_check",
            "post_js_has_canvas",
            "post_js_canvas_count",
            "post_js_interactive_control_count",
            "has_canvas",
            "canvas_count",
            "interactive_control_count",
        ] {
            if let Some(field) = stdout_value.get(key) {
                value[key] = field.clone();
            }
        }
    } else if !logs.raw_stdout_excerpt.is_empty() {
        value["raw_stdout_excerpt"] = json!(logs.raw_stdout_excerpt);
    }
    if !logs.stderr_excerpt.is_empty() {
        value["stderr_excerpt"] = json!(logs.stderr_excerpt);
    }
    value
}

/// A script that exits non-zero never counts as a success, even when it wrote
/// `ok: true` evidence first. Steps and diagnostics stay as the explanation.
fn fail_ok_evidence_after_nonzero_exit(mut value: Value, exit_code: Option<i32>) -> Value {
    if value.get("ok").and_then(Value::as_bool) != Some(true) {
        return value;
    }
    let exit = exit_code.map_or_else(|| "a signal".to_string(), |code| code.to_string());
    value["ok"] = json!(false);
    value["status"] = json!("failed");
    value["failure_kind"] = json!("probe_command_failed");
    value["browser_failure_kind"] = json!("probe_command_failed");
    value["error"] = json!(format!(
        "probe script exited non-zero ({exit}) despite ok:true evidence"
    ));
    value
}

fn stage_from_probe_output(output: &str) -> Option<String> {
    output
        .lines()
        .rev()
        .filter_map(stage_from_probe_output_line)
        .next()
}

fn stage_from_probe_output_line(line: &str) -> Option<String> {
    serde_json::from_str::<Value>(line.trim())
        .ok()
        .and_then(|value| {
            value
                .get("stage")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .filter(|stage| !stage.is_empty())
}

fn read_interaction_value(path: &Path) -> Option<Value> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .filter(Value::is_object)
}

#[allow(clippy::too_many_arguments, reason = "excerpt args stay separate")]
fn observation_from_value(
    evidence_path: &Path,
    script_path: &Path,
    url: &str,
    value: Value,
    started: Instant,
    output_excerpt: String,
    stdout_excerpt: String,
    stderr_excerpt: String,
    raw_stdout_excerpt: String,
    child_spawned: bool,
    child_reaped: bool,
    playwright_resolution: Option<PlaywrightResolution>,
) -> BrowserInteractionObservation {
    observation_decode::decode_observation(
        observation_decode::DecodeContext {
            evidence_path,
            script_path,
            url,
            elapsed_ms: started.elapsed().as_millis(),
            output_excerpt,
            stdout_excerpt,
            stderr_excerpt,
            raw_stdout_excerpt,
            child_spawned,
            child_reaped,
            playwright_resolution,
        },
        &value,
    )
}

#[allow(clippy::too_many_arguments, reason = "excerpt args stay separate")]
fn failure_observation(
    root: &Path,
    evidence_path: &Path,
    script_path: &Path,
    port: u16,
    started: Instant,
    failure_kind: &str,
    output_excerpt: &str,
    stdout_raw: &str,
    stdout_excerpt: &str,
    stderr_excerpt: &str,
    raw_stdout_excerpt: &str,
    child_spawned: bool,
    child_reaped: bool,
    playwright_resolution: Option<PlaywrightResolution>,
) -> BrowserInteractionObservation {
    let url = format!("http://127.0.0.1:{port}/");
    if failure_kind == "probe_command_failed"
        && let Some(mut value) = stdout_failure_json(stdout_raw)
    {
        if value.get("stderr_excerpt").is_none() && !stderr_excerpt.is_empty() {
            value["stderr_excerpt"] = json!(stderr_excerpt);
        }
        let observation = observation_from_value(
            evidence_path,
            script_path,
            &url,
            value,
            started,
            output_excerpt.to_string(),
            stdout_excerpt.to_string(),
            stderr_excerpt.to_string(),
            raw_stdout_excerpt.to_string(),
            child_spawned,
            child_reaped,
            playwright_resolution,
        );
        mirror_interaction_observation(root, evidence_path, &observation);
        return observation;
    }
    let stage = stage_from_probe_output(output_excerpt).unwrap_or_default();
    let failure_kind = normalized_interaction_failure_kind(
        false,
        &stage,
        failure_kind,
        output_excerpt,
        output_excerpt,
        None,
        "",
    );
    let remediation = interaction_failure_remediation(&failure_kind);
    let observation = BrowserInteractionObservation {
        ok: false,
        status: "failed".to_string(),
        url: url.clone(),
        evidence_path: evidence_path.to_path_buf(),
        script_path: script_path.to_path_buf(),
        steps: Vec::new(),
        before_marker: String::new(),
        after_marker: String::new(),
        input_before_marker: String::new(),
        input_after_marker: String::new(),
        recovery_before_marker: String::new(),
        recovery_after_marker: String::new(),
        recovery_control: String::new(),
        input_state_changed: false,
        input_contract_state_changed: false,
        input_state_evaluated_after_start: false,
        probe_mode: "heuristic".to_string(),
        contract_hook_status: "unknown".to_string(),
        candidate_table: Vec::new(),
        input_dispatches: Vec::new(),
        canvas_snapshots: Vec::new(),
        canvas_blank_before_start: None,
        canvas_blank_after_start: None,
        canvas_blank_after_inputs: None,
        canvas_not_redrawn_after_start: false,
        state_dimensions_changed: Vec::new(),
        surface_fit: None,
        restart_hook_reachable_after_start: false,
        restart_hook_count_after_start: 0,
        persistence_after_reload: "not_evaluated".to_string(),
        persistence_after_reload_reason: "reload_failed".to_string(),
        persistence_changed_dimensions: Vec::new(),
        persistence_before_reload_marker: String::new(),
        persistence_after_reload_marker: String::new(),
        action_hooks: Vec::new(),
        text_entry: "not_evaluated".to_string(),
        text_entry_target: String::new(),
        typed_token: String::new(),
        token_echoed: false,
        echo_latency_ms: None,
        token_echoed_after_reload: false,
        token_echo_after_reload_latency_ms: None,
        text_input_state_change: false,
        primary_transition_observed: false,
        start_control_found: true,
        informational_failure_kinds: Vec::new(),
        http_mutation_observations: Vec::new(),
        recovery_transition_observed: false,
        recovery_transition_not_observed: false,
        failure_kind,
        stage,
        error: String::new(),
        remediation,
        duration_ms: started.elapsed().as_millis(),
        output_excerpt: eval_events::body_snippet(output_excerpt),
        stdout_excerpt: eval_events::body_snippet(stdout_excerpt),
        stderr_excerpt: eval_events::body_snippet(stderr_excerpt),
        raw_stdout_excerpt: eval_events::body_snippet(raw_stdout_excerpt),
        child_spawned,
        child_reaped,
        playwright_resolution,
        server_http_status: None,
        server_http_error: String::new(),
        navigation_failure_kind: String::new(),
        cold_start_ms: None,
        measured_navigation_ms: None,
        has_canvas: None,
        interactive_control_count: None,
    };
    mirror_interaction_observation(root, evidence_path, &observation);
    observation
}

fn interaction_failure_json(
    url: &str,
    failure_kind: &str,
    output_excerpt: &str,
    duration_ms: u128,
) -> Value {
    json!({
        "ok": false,
        "status": "failed",
        "url": url,
        "steps": [],
        "failure_kind": failure_kind,
        "browser_failure_kind": failure_kind,
        "duration_ms": duration_ms,
        "output_excerpt": eval_events::body_snippet(output_excerpt),
    })
}

fn normalized_interaction_failure_kind(
    ok: bool,
    stage: &str,
    raw_failure_kind: &str,
    error: &str,
    output_excerpt: &str,
    server_http_status: Option<i64>,
    server_http_error: &str,
) -> String {
    if ok {
        return String::new();
    }
    let combined = format!("{raw_failure_kind}\n{error}\n{output_excerpt}");
    if playwright_browser_binaries_missing(&combined) {
        return "probe_dependency_missing:browser_binaries_missing".to_string();
    }
    if playwright_module_missing(&combined) {
        return "probe_dependency_missing:playwright_module_missing".to_string();
    }
    if raw_failure_kind.starts_with("probe_dependency_missing")
        || raw_failure_kind.starts_with("probe_infrastructure_failed")
    {
        return raw_failure_kind.to_string();
    }
    if matches!(
        raw_failure_kind,
        "app_route_unresponsive" | "app_route_unstable"
    ) {
        return raw_failure_kind.to_string();
    }
    if raw_failure_kind == "interaction_state_change_missing"
        || raw_failure_kind == "input_state_change_missing"
    {
        return "input_state_change_missing_after_start".to_string();
    }
    if raw_failure_kind.starts_with("probe_navigation_failed") {
        if server_http_status.is_some() && server_http_error.trim().is_empty() {
            return "app_route_unresponsive".to_string();
        }
        return "probe_infrastructure_failed:server_unreachable".to_string();
    }
    if raw_failure_kind == "probe_script_error"
        && stage == "navigating"
        && server_http_status.is_some()
        && server_http_error.trim().is_empty()
        && looks_like_navigation_error(&combined)
    {
        return "app_route_unresponsive".to_string();
    }
    if raw_failure_kind == "probe_script_error" {
        return "probe_infrastructure_failed:probe_script_error".to_string();
    }
    if probe_stage_before_observation(stage)
        || matches!(
            raw_failure_kind,
            "probe_script_write_failed"
                | "probe_stdio_open_failed"
                | "probe_spawn_failed"
                | "probe_status_unreadable"
                | "probe_timeout"
                | "probe_command_failed"
                | "probe_evidence_missing"
        )
    {
        let detail = if raw_failure_kind.trim().is_empty() {
            "unknown"
        } else {
            raw_failure_kind.trim()
        };
        return format!("probe_infrastructure_failed:{detail}");
    }
    raw_failure_kind.to_string()
}

fn probe_stage_before_observation(stage: &str) -> bool {
    matches!(
        stage,
        "resolving" | "launching" | "navigating" | "warmup_navigation" | "measured_navigation"
    )
}

fn looks_like_navigation_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("page.goto")
        || lower.contains("net::err_")
        || lower.contains("navigation")
        || lower.contains("timeout")
        || lower.contains("page crashed")
        || lower.contains("target closed")
}

fn playwright_module_missing(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("cannot find module 'playwright'")
        || lower.contains("cannot find module \"playwright\"")
        || lower.contains("module_not_found")
}

fn playwright_browser_binaries_missing(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("executable doesn't exist")
        || lower.contains("browser executable not found")
        || lower.contains("please run the following command to download new browsers")
        || lower.contains("playwright install")
}

fn interaction_failure_remediation(failure_kind: &str) -> String {
    if failure_kind == "probe_dependency_missing:browser_binaries_missing" {
        PLAYWRIGHT_BROWSER_BINARIES_REMEDIATION.to_string()
    } else if failure_kind == "probe_dependency_missing:playwright_module_missing"
        || failure_kind.starts_with("probe_infrastructure_failed")
    {
        INTERACTION_PROBE_SETUP_REMEDIATION.to_string()
    } else {
        String::new()
    }
}

fn interaction_failure_category(failure_kind: &str, stage: &str) -> &'static str {
    let _ = stage;
    if failure_kind.starts_with("probe_dependency_missing")
        || failure_kind.starts_with("probe_infrastructure_failed")
    {
        "infrastructure"
    } else if failure_kind.is_empty() {
        ""
    } else {
        "app"
    }
}

fn interaction_observation_json(observation: &BrowserInteractionObservation) -> Value {
    let mut value = json!({
        "ok": observation.ok,
        "status": observation.status,
        "url": observation.url,
        "interaction_success": observation.ok,
        "interaction_performed": observation.ok,
        "input_event_observed": observation.steps.iter().any(|step| step == "control_input_dispatched")
            || observation.text_entry == "entered",
        "input_state_change": observation.input_state_changed,
        "input_contract_state_change": observation.input_contract_state_changed,
        "state_changed": observation.input_state_changed,
        "visible_state_changed": observation.input_state_changed,
        "start_transition": observation.steps.iter().any(|step| step == "start_transition")
            || observation.recovery_transition_observed,
        "input_state_evaluated_after_start": observation.input_state_evaluated_after_start,
        "probe_mode": observation.probe_mode.as_str(),
        "contract_hook_status": observation.contract_hook_status.as_str(),
        "candidate_table": &observation.candidate_table,
        "input_dispatches": &observation.input_dispatches,
        "canvas_snapshots": &observation.canvas_snapshots,
        "canvas_blank_before_start": observation.canvas_blank_before_start,
        "canvas_blank_after_start": observation.canvas_blank_after_start,
        "canvas_blank_after_inputs": observation.canvas_blank_after_inputs,
        "canvas_not_redrawn_after_start": observation.canvas_not_redrawn_after_start,
        "state_dimensions_changed": &observation.state_dimensions_changed,
        "surface_fit": &observation.surface_fit,
        "restart_hook_reachable_after_start": observation.restart_hook_reachable_after_start,
        "restart_hook_count_after_start": observation.restart_hook_count_after_start,
        "persistence_after_reload": observation.persistence_after_reload,
        "persistence_after_reload_reason": observation.persistence_after_reload_reason,
        "persistence_changed_dimensions": &observation.persistence_changed_dimensions,
        "persistence_before_reload_marker": observation.persistence_before_reload_marker,
        "persistence_after_reload_marker": observation.persistence_after_reload_marker,
        "action_hooks": &observation.action_hooks,
        "text_entry": observation.text_entry,
        "text_entry_target": observation.text_entry_target,
        "typed_token": observation.typed_token,
        "token_echoed": observation.token_echoed,
        "echo_latency_ms": observation.echo_latency_ms,
        "token_echoed_after_reload": observation.token_echoed_after_reload,
        "token_echo_after_reload_latency_ms": observation.token_echo_after_reload_latency_ms,
        "text_input_state_change": observation.text_input_state_change,
        "primary_start_transition": observation.primary_transition_observed,
        "start_control_found": observation.start_control_found,
        "primary_start_transition_missing": !observation.primary_transition_observed
            && observation.steps.iter().any(|step| step == "start_transition"),
        "informational_failure_kinds": &observation.informational_failure_kinds,
        "http_mutation_observations": &observation.http_mutation_observations,
        "recovery_transition": observation.recovery_transition_observed,
        "recovery_transition_status": if observation.recovery_transition_observed {
            "observed"
        } else if observation.recovery_transition_not_observed {
            "not_observed"
        } else {
            "unknown"
        },
        "stage": observation.stage,
        "failure_category": interaction_failure_category(&observation.failure_kind, &observation.stage),
        "remediation": observation.remediation,
        "steps": observation.steps,
        "before_marker": observation.before_marker,
        "after_marker": observation.after_marker,
        "input_before_marker": observation.input_before_marker,
        "input_after_marker": observation.input_after_marker,
        "recovery_before_marker": observation.recovery_before_marker,
        "recovery_after_marker": observation.recovery_after_marker,
        "duration_ms": observation.duration_ms,
        "cold_start_ms": observation.cold_start_ms,
        "measured_navigation_ms": observation.measured_navigation_ms,
        "probe": {
            "script_path": observation.script_path.display().to_string(),
            "output_excerpt": observation.output_excerpt,
            "child_spawned": observation.child_spawned,
            "child_reaped": observation.child_reaped,
            "stage": observation.stage,
        }
    });
    if let Some(cold_start_ms) = observation.cold_start_ms {
        value["probe"]["cold_start_ms"] = json!(cold_start_ms);
    }
    if let Some(measured_navigation_ms) = observation.measured_navigation_ms {
        value["probe"]["measured_navigation_ms"] = json!(measured_navigation_ms);
    }
    if !observation.recovery_control.is_empty() {
        value["recovery_control"] = json!(observation.recovery_control);
    }
    if !observation.failure_kind.is_empty() {
        value["failure_kind"] = json!(observation.failure_kind);
        value["browser_failure_kind"] = json!(observation.failure_kind);
    }
    if !observation.output_excerpt.is_empty() {
        value["output_excerpt"] = json!(observation.output_excerpt);
    }
    if !observation.error.is_empty() {
        value["error"] = json!(observation.error);
        value["probe"]["error"] = json!(observation.error);
    }
    if !observation.stdout_excerpt.is_empty() {
        value["stdout_excerpt"] = json!(observation.stdout_excerpt);
        value["probe"]["stdout_excerpt"] = json!(observation.stdout_excerpt);
    }
    if !observation.stderr_excerpt.is_empty() {
        value["stderr_excerpt"] = json!(observation.stderr_excerpt);
        value["probe"]["stderr_excerpt"] = json!(observation.stderr_excerpt);
    }
    if !observation.raw_stdout_excerpt.is_empty() {
        value["raw_stdout_excerpt"] = json!(observation.raw_stdout_excerpt);
        value["probe"]["raw_stdout_excerpt"] = json!(observation.raw_stdout_excerpt);
    }
    if let Some(status) = observation.server_http_status {
        value["server_http_status"] = json!(status);
        value["server_check"] = json!({
            "ok": observation.server_http_error.is_empty(),
            "status": status,
            "error": observation.server_http_error.as_str(),
        });
    } else if !observation.server_http_error.is_empty() {
        value["server_http_error"] = json!(observation.server_http_error.as_str());
        value["server_check"] = json!({
            "ok": false,
            "status": Value::Null,
            "error": observation.server_http_error.as_str(),
        });
    }
    if !observation.navigation_failure_kind.is_empty() {
        value["navigation_failure_kind"] = json!(observation.navigation_failure_kind);
        value["probe"]["navigation_failure_kind"] = json!(observation.navigation_failure_kind);
    }
    if let Some(has_canvas) = observation.has_canvas {
        value["has_canvas"] = json!(has_canvas);
        value["post_js_has_canvas"] = json!(has_canvas);
        value["route_rendered_quality"] = json!(if has_canvas {
            "rendered"
        } else {
            "rendered_without_expected_surface"
        });
    }
    if let Some(count) = observation.interactive_control_count {
        value["interactive_control_count"] = json!(count);
        value["post_js_interactive_control_count"] = json!(count);
    }
    if let Some(resolution) = &observation.playwright_resolution {
        value["playwright_resolution"] = json!(resolution);
        value["playwright_resolution_location"] = json!(resolution.location);
        value["playwright_version"] = json!(resolution.version);
        value["probe"]["playwright_resolution_location"] = json!(resolution.location);
    }
    value
}

fn mirror_interaction_observation(
    root: &Path,
    evidence_path: &Path,
    observation: &BrowserInteractionObservation,
) {
    write_interaction_value(
        root,
        evidence_path,
        &interaction_observation_json(observation),
    );
}

pub fn write_interaction_value(root: &Path, evidence_path: &Path, value: &Value) {
    if screen_only::active() {
        screen_only::write_value(root, evidence_path, value);
        return;
    }
    let mut value = value.clone();
    if let Some(context) = crate::sensitive_data::active_for(Some(root)) {
        context.scrub_value_lenient(&mut value);
    }
    if let Ok(text) = serde_json::to_string_pretty(&value) {
        write_text(evidence_path, &format!("{text}\n"));
        let workspace_path = browser_interaction_evidence_path(root);
        if workspace_path != evidence_path {
            write_text(&workspace_path, &format!("{text}\n"));
        }
    }
}

fn write_text(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, text);
}

#[cfg(test)]
fn load_test_availability_override(root: &Path) -> Option<ProbeAvailability> {
    let path = root
        .join(".anvil")
        .join("evidence")
        .join("interaction-probe-availability.json");
    let text = std::fs::read_to_string(path).ok()?;
    let value = serde_json::from_str::<Value>(&text).ok()?;
    let available = value
        .get("available")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if available {
        Some(ProbeAvailability::Available(PlaywrightResolution {
            module_path: value
                .get("module_path")
                .and_then(Value::as_str)
                .unwrap_or("test/node_modules/playwright/index.js")
                .to_string(),
            module_dir: value
                .get("module_dir")
                .and_then(Value::as_str)
                .unwrap_or("test/node_modules/playwright")
                .to_string(),
            node_path: value
                .get("node_path")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(ToOwned::to_owned),
            location: value
                .get("location")
                .and_then(Value::as_str)
                .unwrap_or("test_override")
                .to_string(),
            version: value
                .get("version")
                .and_then(Value::as_str)
                .unwrap_or("0.0.0-test")
                .to_string(),
        }))
    } else {
        Some(ProbeAvailability::Unavailable(
            value
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("playwright_not_installed")
                .to_string(),
        ))
    }
}

#[cfg(test)]
fn load_test_result_override(root: &Path) -> Option<Value> {
    if let Some(value) = load_test_result_sequence_override(root) {
        return Some(value);
    }
    let path = root
        .join(".anvil")
        .join("evidence")
        .join("interaction-probe-result.json");
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .filter(Value::is_object)
}

#[cfg(test)]
fn load_test_result_sequence_override(root: &Path) -> Option<Value> {
    let path = root
        .join(".anvil")
        .join("evidence")
        .join("interaction-probe-results.json");
    let text = std::fs::read_to_string(&path).ok()?;
    let mut values = serde_json::from_str::<Vec<Value>>(&text).ok()?;
    if values.is_empty() {
        return None;
    }
    let value = values.remove(0);
    write_text(
        &path,
        &format!("{}\n", serde_json::to_string_pretty(&values).ok()?),
    );
    value.is_object().then_some(value)
}

#[cfg(test)]
fn load_test_node_program_override(root: &Path) -> Option<PathBuf> {
    let path = root
        .join(".anvil")
        .join("evidence")
        .join("interaction-probe-node-program.json");
    let text = std::fs::read_to_string(path).ok()?;
    let value = serde_json::from_str::<Value>(&text).ok()?;
    value
        .get("node_program")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

#[cfg(test)]
pub fn write_test_availability_override(root: &Path, available: bool) {
    write_test_availability_override_with_resolution(root, available, None);
}

#[cfg(test)]
pub fn write_test_availability_override_with_resolution(
    root: &Path,
    available: bool,
    resolution: Option<&PlaywrightResolution>,
) {
    let path = root
        .join(".anvil")
        .join("evidence")
        .join("interaction-probe-availability.json");
    let mut value = json!({
        "available": available,
        "reason": if available { "" } else { "playwright_not_installed" },
    });
    if let Some(resolution) = resolution {
        value["module_path"] = json!(resolution.module_path);
        value["module_dir"] = json!(resolution.module_dir);
        value["node_path"] = json!(resolution.node_path.clone().unwrap_or_default());
        value["location"] = json!(resolution.location);
        value["version"] = json!(resolution.version);
    }
    write_text(
        &path,
        &format!("{}\n", serde_json::to_string_pretty(&value).unwrap()),
    );
}

#[cfg(test)]
pub fn write_test_result_override(root: &Path, value: &Value) {
    let path = root
        .join(".anvil")
        .join("evidence")
        .join("interaction-probe-result.json");
    write_text(
        &path,
        &format!("{}\n", serde_json::to_string_pretty(value).unwrap()),
    );
}

#[cfg(test)]
pub fn write_test_result_overrides(root: &Path, values: &[Value]) {
    let path = root
        .join(".anvil")
        .join("evidence")
        .join("interaction-probe-results.json");
    write_text(
        &path,
        &format!("{}\n", serde_json::to_string_pretty(values).unwrap()),
    );
}

#[cfg(test)]
pub fn write_test_node_program_override(root: &Path, node_program: &Path) {
    let path = root
        .join(".anvil")
        .join("evidence")
        .join("interaction-probe-node-program.json");
    write_text(
        &path,
        &format!(
            "{}\n",
            serde_json::to_string_pretty(&json!({
                "node_program": node_program.display().to_string(),
            }))
            .unwrap()
        ),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::process::Command;
    use std::thread;

    #[test]
    fn invalid_surface_fit_measurements_fall_back_to_defaults() {
        let fit = observation_decode::surface_fit_from_value(&serde_json::json!({
            "surface_fit": {
                "surface": "canvas",
                "fits_viewport": false,
                "overflow_top_px": 1e30,
                "viewport_width_px": 1280
            }
        }))
        .expect("surface fit present");
        assert_eq!(fit.overflow_top_px, 0);
        assert_eq!(fit.viewport_width_px, 1280);
    }

    #[test]
    fn embedded_interaction_probe_asset_bytes_are_frozen() {
        let digest = Sha256::digest(interaction_probe_script().as_bytes());
        assert_eq!(
            format!("{digest:x}"),
            "632b79f90a5952effa3c2bacac5e07aa354e27d6961536a99a8ff9817bfedbd5"
        );
        let script = interaction_probe_script();
        assert!(script.contains("HELD_INPUT_OBSERVE_MS"));
        assert!(script.contains("input_key_hold"));
        assert!(script.contains("canvas_not_redrawn_after_start"));
        assert!(script.contains("startControl.isEnabled()"));
        assert!(script.contains("changedTopLevelStateKeys(input_before_marker, beforeReloadText)"));
        assert!(script.contains("!start_control_found && !textEntryObserved"));
        assert!(script.starts_with("// Persistence commit witness (IC-44)."));
    }

    #[test]
    fn unavailable_playwright_has_no_evidence_side_effect() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            playwright_availability(dir.path()),
            ProbeAvailability::Unavailable("playwright_not_installed".to_string())
        );
        let path = browser_interaction_evidence_path(dir.path());
        let outcome = probe_browser_interaction_against_running_server(
            dir.path(),
            34001,
            dir.path(),
            &path,
            Duration::from_millis(10),
        );
        assert_eq!(
            outcome,
            InteractionProbeOutcome::Unavailable("playwright_not_installed".to_string())
        );
        assert!(!path.exists(), "unavailable probe must not write evidence");
    }

    #[test]
    #[cfg(unix)]
    fn stale_record_and_missing_empty_or_corrupt_child_output_are_not_pass() {
        for (label, write_output) in [
            ("missing", ""),
            ("empty", ": > \"$3\"\n"),
            ("corrupt", "printf '{bad' > \"$3\"\n"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let fake_node = dir.path().join("fake-node.sh");
            crate::exec_fixture::stage(
                &fake_node,
                Some(&format!("#!/bin/sh\n{write_output}exit 0\n")),
                "755",
            );
            write_test_availability_override(dir.path(), true);
            write_test_node_program_override(dir.path(), &fake_node);
            let run_dir = dir.path().join(".anvil/runs/stale");
            std::fs::create_dir_all(&run_dir).unwrap();
            let path = run_dir.join("browser-interaction.json");
            let pass = "{\"ok\":true,\"status\":\"passed\",\"start_transition\":true,\"input_state_change\":true}";
            std::fs::write(&path, pass).unwrap();
            let workspace_path = browser_interaction_evidence_path(dir.path());
            std::fs::create_dir_all(workspace_path.parent().unwrap()).unwrap();
            std::fs::write(&workspace_path, pass).unwrap();
            let outcome = probe_browser_interaction_against_running_server(
                dir.path(),
                34001,
                &run_dir,
                &path,
                Duration::from_secs(1),
            );
            let observation = outcome.observation().expect("observation");
            assert!(!observation.ok, "{label}: {observation:?}");
            assert_eq!(
                observation.failure_kind, "probe_infrastructure_failed:probe_evidence_missing",
                "{label}: {observation:?}"
            );
            let written = std::fs::read_to_string(&path).unwrap();
            assert!(written.contains("\"ok\": false"), "{label}: {written}");
        }
    }

    #[test]
    fn fake_available_probe_writes_ok_evidence() {
        let dir = tempfile::tempdir().unwrap();
        write_test_availability_override(dir.path(), true);
        write_test_result_override(
            dir.path(),
            &json!({
                "ok": true,
                "status": "passed",
                "start_transition": true,
                "input_state_evaluated_after_start": true,
                "input_state_change": true,
                "state_changed": true,
                "visible_state_changed": true,
                "steps": ["surface_visible", "start_transition", "control_input_dispatched", "input_state_evaluated_after_start", "input_state_change"],
                "before_marker": "before",
                "after_marker": "after",
                "duration_ms": 17
            }),
        );
        let run_dir = dir.path().join(".anvil/runs/test");
        let path = run_dir.join("browser-interaction.json");
        let outcome = probe_browser_interaction_against_running_server(
            dir.path(),
            34001,
            &run_dir,
            &path,
            Duration::from_secs(1),
        );
        let observation = outcome.observation().expect("observation");
        assert!(observation.ok, "{observation:?}");
        assert!(path.is_file(), "run evidence");
        assert!(
            browser_interaction_evidence_path(dir.path()).is_file(),
            "workspace evidence mirror"
        );
        let text = std::fs::read_to_string(path).unwrap();
        assert!(text.contains("start_transition"));
        assert!(text.contains("\"interaction_success\": true"));
    }

    #[test]
    fn fake_available_probe_writes_failure_evidence() {
        let dir = tempfile::tempdir().unwrap();
        write_test_availability_override(dir.path(), true);
        write_test_result_override(
            dir.path(),
            &json!({
                "ok": false,
                "status": "failed",
                "steps": ["surface_visible", "control_input_dispatched"],
                "before_marker": "same",
                "after_marker": "same",
                "failure_kind": "start_transition_missing",
                "duration_ms": 21
            }),
        );
        let path = dir.path().join(".anvil/runs/test/browser-interaction.json");
        let outcome = probe_browser_interaction_against_running_server(
            dir.path(),
            34001,
            path.parent().unwrap(),
            &path,
            Duration::from_secs(1),
        );
        let observation = outcome.observation().expect("observation");
        assert!(!observation.ok, "{observation:?}");
        assert_eq!(observation.failure_kind, "start_transition_missing");
        let text = std::fs::read_to_string(path).unwrap();
        assert!(text.contains("\"ok\": false"));
        assert!(text.contains("start_transition_missing"));
    }

    fn observe_probe_value(value: Value) -> BrowserInteractionObservation {
        let dir = tempfile::tempdir().unwrap();
        observation_from_value(
            &dir.path().join("browser-interaction.json"),
            &dir.path().join("browser-interaction-probe.cjs"),
            "http://127.0.0.1:34001/",
            value,
            Instant::now(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            false,
            true,
            None,
        )
    }

    #[test]
    fn normalized_interaction_json_preserves_persistence_not_evaluated_reason() {
        let observation = observe_probe_value(json!({
            "ok": true,
            "status": "passed",
            "start_transition": true,
            "input_state_evaluated_after_start": true,
            "input_state_change": true,
            "state_changed": true,
            "visible_state_changed": true,
            "text_entry": "entered",
            "text_entry_target": "input:data-anvil-action=input",
            "persistence_after_reload": "not_evaluated",
            "persistence_after_reload_reason": "no_mutation_observed",
            "steps": [
                "surface_visible",
                "start_transition",
                "input_state_change",
                "persistence_reload:not_evaluated"
            ]
        }));

        assert_eq!(
            observation.persistence_after_reload, "not_evaluated",
            "{observation:?}"
        );
        assert_eq!(
            observation.persistence_after_reload_reason,
            "no_mutation_observed"
        );
        let projected = interaction_observation_json(&observation);
        assert_eq!(
            projected
                .get("persistence_after_reload_reason")
                .and_then(Value::as_str),
            Some("no_mutation_observed")
        );
    }

    #[test]
    fn normalized_interaction_json_preserves_restart_reachability_after_start() {
        let observation = observe_probe_value(json!({
            "ok": true,
            "status": "passed",
            "start_transition": true,
            "input_state_evaluated_after_start": true,
            "input_state_change": true,
            "state_changed": true,
            "visible_state_changed": true,
            "restart_hook_reachable_after_start": true,
            "restart_hook_count_after_start": 1,
            "steps": [
                "surface_visible",
                "start_transition",
                "input_state_change",
                "restart_hook_reachable_after_start"
            ]
        }));

        assert!(observation.restart_hook_reachable_after_start);
        assert_eq!(observation.restart_hook_count_after_start, 1);
        let projected = interaction_observation_json(&observation);
        assert_eq!(
            projected
                .get("restart_hook_reachable_after_start")
                .and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            projected
                .get("restart_hook_count_after_start")
                .and_then(Value::as_u64),
            Some(1)
        );
    }

    #[test]
    fn normalized_interaction_json_preserves_surface_fit_telemetry() {
        let observation = observe_probe_value(json!({
            "ok": true,
            "status": "passed",
            "start_transition": true,
            "input_state_evaluated_after_start": true,
            "input_state_change": true,
            "state_changed": true,
            "visible_state_changed": true,
            "surface_fit": {
                "surface": "canvas",
                "fits_viewport": false,
                "overflow_top_px": 0,
                "overflow_right_px": 22,
                "overflow_bottom_px": 0,
                "overflow_left_px": 0,
                "viewport_width_px": 390,
                "viewport_height_px": 844,
                "rect_width_px": 412,
                "rect_height_px": 600
            },
            "steps": [
                "surface_visible",
                "start_transition",
                "input_state_change"
            ]
        }));

        let fit = observation.surface_fit.as_ref().expect("surface fit");
        assert_eq!(fit.surface, "canvas");
        assert!(!fit.fits_viewport);
        assert_eq!(fit.overflow_right_px, 22);
        let projected = interaction_observation_json(&observation);
        assert_eq!(
            projected
                .get("surface_fit")
                .and_then(|fit| fit.get("overflow_right_px"))
                .and_then(Value::as_i64),
            Some(22)
        );
    }

    #[test]
    fn probe_script_error_uses_infrastructure_taxonomy_with_error_and_remediation() {
        let observation = observe_probe_value(json!({
            "ok": false,
            "status": "failed",
            "stage": "observing",
            "failure_kind": "probe_script_error",
            "error": "locator.click: Timeout 5000ms exceeded",
            "steps": ["surface_visible"],
            "server_http_status": 200,
            "server_check": {"ok": true, "status": 200, "error": ""}
        }));

        assert!(!observation.ok, "{observation:?}");
        assert_eq!(
            observation.failure_kind,
            "probe_infrastructure_failed:probe_script_error"
        );
        let projected = interaction_observation_json(&observation);
        assert_eq!(
            projected.get("failure_category").and_then(Value::as_str),
            Some("infrastructure")
        );
        assert!(
            observation.error.contains("locator.click"),
            "{observation:?}"
        );
        assert!(
            observation.remediation.contains("setup-interaction-probe"),
            "{observation:?}"
        );
    }

    #[test]
    fn observed_state_dimensions_make_persistence_reload_evaluated() {
        let marker = r#"{"states":[{"index":0,"state":{"notesCount":0,"activeNoteId":null}}]}"#;
        let observation = observe_probe_value(json!({
            "ok": true,
            "status": "passed",
            "start_transition": true,
            "input_state_evaluated_after_start": true,
            "input_state_change": true,
            "state_changed": true,
            "visible_state_changed": true,
            "text_entry": "entered",
            "text_entry_target": "textarea:data-anvil-action=input",
            "state_dimensions_changed": ["notesCount", "activeNoteId"],
            "persistence_before_reload_marker": marker,
            "persistence_after_reload_marker": marker,
            "persistence_after_reload": "not_evaluated",
            "persistence_after_reload_reason": "no_mutation_observed",
            "steps": [
                "surface_visible",
                "start_transition",
                "input_state_change",
                "persistence_reload:not_evaluated"
            ]
        }));

        assert_eq!(observation.persistence_after_reload, "preserved");
        assert_eq!(observation.persistence_after_reload_reason, "");
        assert_eq!(
            observation.persistence_changed_dimensions,
            vec!["activeNoteId".to_string(), "notesCount".to_string()]
        );
    }

    #[test]
    fn legacy_not_evaluated_interaction_reason_is_inferred() {
        let observation = observe_probe_value(json!({
            "ok": true,
            "status": "passed",
            "start_transition": true,
            "input_state_evaluated_after_start": true,
            "input_state_change": false,
            "state_changed": false,
            "visible_state_changed": false,
            "text_entry": "not_evaluated",
            "text_entry_target": "",
            "persistence_after_reload": "not_evaluated",
            "steps": ["surface_visible", "start_transition", "persistence_reload:not_evaluated"]
        }));

        assert_eq!(
            observation.persistence_after_reload_reason,
            "no_text_entry_surface"
        );
    }

    pub(super) fn node_available() -> bool {
        matches!(
            Command::new("node")
                .arg("--version")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status(),
            Ok(status) if status.success()
        )
    }

    pub(super) fn spawn_probe_http_server() -> Option<(u16, thread::JoinHandle<()>)> {
        let listener = match TcpListener::bind(("127.0.0.1", 0)) {
            Ok(listener) => listener,
            Err(err) => {
                eprintln!(
                    "skipping fake interaction probe scenario because loopback bind failed: {err}"
                );
                return None;
            }
        };
        let port = listener.local_addr().unwrap().port();
        if let Err(err) = listener.set_nonblocking(true) {
            eprintln!(
                "skipping fake interaction probe scenario because loopback setup failed: {err}"
            );
            return None;
        }
        let handle = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let mut buffer = [0_u8; 1024];
                        let _ = stream.read(&mut buffer);
                        let body = "<!doctype html><title>fake probe</title>";
                        let response = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(response.as_bytes());
                        return;
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => return,
                }
            }
        });
        Some((port, handle))
    }

    fn install_fake_playwright(root: &Path, scenario: &str) -> PlaywrightResolution {
        let node_modules = root.join("node_modules");
        let playwright_dir = node_modules.join("playwright");
        std::fs::create_dir_all(&playwright_dir).unwrap();
        std::fs::write(
            playwright_dir.join("package.json"),
            "{\"version\":\"0.0.0-fake\"}\n",
        )
        .unwrap();
        let module = r#"const scenario = "__SCENARIO__";
const ELEMENT_NODE = 1;
const TEXT_NODE = 3;

class FakeElement {
  constructor(page, kind, text = "") {
    this.page = page;
    this.kind = kind;
    this.attrs = {};
    this.disabled = false;
    this.value = "";
    this._textContent = text;
    this.tagName = kind === "textarea" ? "TEXTAREA" : kind === "button" ? "BUTTON" : "DIV";
    this.nodeType = ELEMENT_NODE;
  }

  get textContent() {
    return this.kind === "body" ? this.innerText : this._textContent;
  }

  set textContent(value) {
    this._textContent = String(value || "");
  }

  get innerText() {
    if (this.kind !== "body") return this.textContent || this.value || "";
    return this.page.textNodes().map((node) => node.nodeValue).join(" ");
  }

  getAttribute(name) {
    if (this.kind === "state" && name === "data-anvil-state") {
      if (["disabled_submit", "draft_only_persistence", "http_mutation_failure"].includes(scenario)) {
        return JSON.stringify({
          nextTask: this.page.textarea.value,
          todos: this.page.previewText ? [this.page.previewText] : []
        });
      }
      return JSON.stringify({ status: this.page.statusText, player_x: this.page.playerX });
    }
    if (this.kind === "button" && name === "data-anvil-action" && ["disabled_submit", "draft_only_persistence", "http_mutation_failure"].includes(scenario)) {
      return "primary";
    }
    if (this.kind === "button" && name === "data-anvil-action" && scenario === "held_input") {
      return this.page.statusText === "ready" ? "primary" : "restart";
    }
    return Object.prototype.hasOwnProperty.call(this.attrs, name) ? this.attrs[name] : null;
  }

  setAttribute(name, value) {
    this.attrs[name] = String(value);
  }

  contains(node) {
    return node === this || (node && node.parentElement === this);
  }

  getBoundingClientRect() {
    if (this.kind === "button") return { left: 500, top: 300, right: 620, bottom: 340, width: 120, height: 40 };
    if (this.kind === "textarea") return { left: 400, top: 380, right: 720, bottom: 460, width: 320, height: 80 };
    return { left: 0, top: 0, right: 20, bottom: 20, width: 20, height: 20 };
  }
}

class FakeTextNode {
  constructor(value, parentElement) {
    this.nodeType = TEXT_NODE;
    this.nodeValue = value;
    this.parentElement = parentElement;
  }
}

class FakeDocument {
  constructor(page) {
    this.page = page;
    this.title = "Fake notes";
    this.body = page.body;
    this.documentElement = page.root;
  }

  querySelectorAll(selector) {
    return this.page.querySelectorAll(selector);
  }

  querySelector(selector) {
    return this.querySelectorAll(selector)[0] || null;
  }

  createTreeWalker() {
    const nodes = this.page.textNodes();
    let index = 0;
    return {
      nextNode() {
        return nodes[index++] || null;
      }
    };
  }
}

class FakeLocator {
  constructor(page, selector, elements) {
    this.page = page;
    this.selector = selector;
    this.elements = elements;
  }

  first() {
    return new FakeLocator(this.page, this.selector, this.elements.slice(0, 1));
  }

  nth(index) {
    return new FakeLocator(this.page, this.selector, this.elements[index] ? [this.elements[index]] : []);
  }

  async count() {
    return this.elements.length;
  }

  async isEnabled() {
    return this.elements.length > 0 && !this.elements[0].disabled;
  }

  async waitFor() {
    if (!this.elements.length) throw new Error(`no element for ${this.selector}`);
  }

  async evaluateAll(fn, arg) {
    this.page.installGlobals();
    return fn(this.elements, arg);
  }

  async evaluate(fn, arg) {
    if (!this.elements.length) throw new Error(`no element for ${this.selector}`);
    this.page.installGlobals();
    return fn(this.elements[0], arg);
  }

  async click() {
    if (!this.elements.length) throw new Error(`no element for ${this.selector}`);
    if (this.elements[0].disabled) throw new Error(`element is not enabled for ${this.selector}`);
    this.page.clickElement(this.elements[0]);
  }

  async focus() {
    if (!this.elements.length) throw new Error(`no element for ${this.selector}`);
    this.page.activeElement = this.elements[0];
  }

  async fill(value) {
    if (!this.elements.length) throw new Error(`no element for ${this.selector}`);
    this.elements[0].value = value;
    this.page.persistedToken = value;
    this.page.statusText = "draft updated";
  }

  async boundingBox() {
    if (!this.elements.length) return null;
    const box = this.elements[0].getBoundingClientRect();
    return { x: box.left, y: box.top, width: box.width, height: box.height };
  }
}

class FakePage {
  constructor() {
    this.statusText = "ready";
    this.previewText = "";
    this.persistedToken = "";
    this.playerX = 300;
    this.pressedKey = "";
    this.reloaded = false;
    this.gotoCalls = 0;
    this.reloadCalls = 0;
    this.root = new FakeElement(this, "root");
    this.body = new FakeElement(this, "body");
    this.button = new FakeElement(this, "button", "Start");
    this.textarea = new FakeElement(this, "textarea");
    this.state = new FakeElement(this, "state");
    if (["disabled_submit", "draft_only_persistence", "http_mutation_failure"].includes(scenario)) {
      this.button.textContent = "Add task";
      this.button.disabled = true;
    }
    this.activeElement = null;
    this.keyboard = {
      type: async (text) => {
        if (this.activeElement) this.activeElement.value += text;
        this.persistedToken = text;
        if (["disabled_submit", "draft_only_persistence", "http_mutation_failure"].includes(scenario)) this.button.disabled = false;
        setTimeout(() => {
          this.statusText = "draft updated";
        }, 30);
        if (scenario === "immediate") {
          this.previewText = text;
        } else if (scenario === "delayed") {
          setTimeout(() => {
            this.previewText = text;
          }, 500);
        }
      },
      down: async (key) => {
        this.pressedKey = key;
        if (scenario === "held_input") {
          setTimeout(() => {
            if (this.pressedKey === key) {
              this.playerX -= 6;
              this.statusText = "moved";
            }
          }, 40);
        }
      },
      up: async (key) => {
        if (this.pressedKey === key) this.pressedKey = "";
      }
    };
    this.mouse = {
      click: async () => {}
    };
  }

  installGlobals() {
    global.window = {
      innerWidth: 1280,
      innerHeight: 720,
      getComputedStyle: () => ({ visibility: "visible", display: "block", opacity: "1" })
    };
    global.document = new FakeDocument(this);
    global.Node = { ELEMENT_NODE, TEXT_NODE };
    global.NodeFilter = { SHOW_TEXT: 4 };
  }

  querySelectorAll(selector) {
    const out = [];
    const add = (el) => {
      if (el && !out.includes(el)) out.push(el);
    };
    for (const raw of String(selector || "").split(",")) {
      const part = raw.trim();
      if (!part) continue;
      if (part === "*") {
        [this.root, this.body, this.button, this.textarea, this.state].forEach(add);
        continue;
      }
      if (part === "[data-anvil-probe-text-target=\"1\"]" || part === "[data-anvil-probe-text-target='1']") {
        if (this.textarea.getAttribute("data-anvil-probe-text-target") === "1") add(this.textarea);
        continue;
      }
      if (part === '[data-anvil-action="primary"]') {
        if (["held_input", "disabled_submit", "draft_only_persistence", "http_mutation_failure"].includes(scenario) && this.button.getAttribute("data-anvil-action") === "primary") add(this.button);
        continue;
      }
      if (part === '[data-anvil-action="restart"]') {
        if (scenario === "held_input" && this.button.getAttribute("data-anvil-action") === "restart") add(this.button);
        continue;
      }
      if (part === "[data-anvil-action]") {
        if (["held_input", "disabled_submit", "draft_only_persistence", "http_mutation_failure"].includes(scenario)) add(this.button);
        continue;
      }
      if (part.startsWith("[data-anvil-action")) continue;
      if (part.includes("[data-anvil-state]")) add(this.state);
      if (part.includes("button") || part.includes("[role=button]") || part.includes("input[type=button]") || part.includes("input[type=submit]")) {
        add(this.button);
      }
      if (
        part.includes("textarea") ||
        (part.startsWith("input") && !part.startsWith("input[type=button]") && !part.startsWith("input[type=submit]")) ||
        part.includes("select")
      ) {
        if (scenario !== "held_input") add(this.textarea);
      }
    }
    return out;
  }

  textNodes() {
    const nodes = [];
    const push = (value, parent) => {
      if (value) nodes.push(new FakeTextNode(value, parent));
    };
    push(this.button.textContent, this.button);
    push(this.statusText, this.body);
    push(this.previewText, this.body);
    return nodes;
  }

  clickElement(el) {
    if (el === this.button) {
      if (["disabled_submit", "http_mutation_failure"].includes(scenario)) {
        this.previewText = this.persistedToken;
        this.textarea.value = "";
        this.button.disabled = true;
        this.statusText = "task added";
        if (scenario === "http_mutation_failure") this.emitMutationResponse("POST", 405);
        return;
      }
      if (scenario === "draft_only_persistence") {
        this.previewText = "";
        this.button.disabled = false;
        this.statusText = "draft saved";
        return;
      }
      if (scenario === "held_input" && this.statusText !== "ready") {
        this.playerX = 300;
        this.statusText = "restarted";
      } else {
        this.statusText = this.statusText === "started" ? "restarted" : "started";
      }
    }
  }

  locator(selector) {
    return new FakeLocator(this, selector, this.querySelectorAll(selector));
  }

  on(name, handler) {
    if (name === "response") this.responseHandler = handler;
  }

  emitMutationResponse(method, status) {
    if (!this.responseHandler) return;
    this.responseHandler({
      request: () => ({ method: () => method }),
      status: () => status,
      ok: () => status >= 200 && status < 300,
      url: () => "http://127.0.0.1/api/tasks"
    });
  }

  async evaluate(fn, arg) {
    this.installGlobals();
    return fn(arg);
  }

  async goto() {
    this.gotoCalls += 1;
    if (scenario === "never_responding_page") {
      throw new Error("page.goto: Timeout 45000ms exceeded");
    }
    if (scenario === "slow_first_fast_after" && this.gotoCalls === 1) {
      await this.waitForTimeout(120);
    }
    return { status: () => 200 };
  }

  async reload() {
    this.reloadCalls += 1;
    if (scenario === "measured_reload_fail") {
      throw new Error("page.reload: Timeout 12000ms exceeded");
    }
    this.reloaded = true;
    this.statusText = scenario === "held_input" ? "ready" : "reloaded";
    if (scenario === "held_input") this.playerX = 300;
    this.textarea.value = ["disabled_submit", "http_mutation_failure"].includes(scenario) ? "" : this.persistedToken;
    if (["immediate", "delayed", "reload_only"].includes(scenario)) {
      this.previewText = this.persistedToken;
    } else if (["disabled_submit", "http_mutation_failure"].includes(scenario)) {
      this.previewText = this.persistedToken;
      this.button.disabled = true;
    } else if (scenario === "draft_only_persistence") {
      this.previewText = "";
      this.button.disabled = false;
    } else {
      this.previewText = "";
    }
    return { status: () => 200 };
  }

  async waitForTimeout(ms) {
    return new Promise((resolve) => setTimeout(resolve, ms));
  }

  viewportSize() {
    return { width: 1280, height: 720 };
  }
}

module.exports = {
  chromium: {
    launch: async () => ({
      newPage: async () => new FakePage(),
      close: async () => {}
    })
  }
};
"#
        .replace("__SCENARIO__", scenario);
        std::fs::write(playwright_dir.join("index.js"), module).unwrap();
        PlaywrightResolution {
            module_path: playwright_dir.join("index.js").display().to_string(),
            module_dir: playwright_dir.display().to_string(),
            node_path: Some(node_modules.display().to_string()),
            location: "fake_playwright".to_string(),
            version: "0.0.0-fake".to_string(),
        }
    }

    /// Wall-clock budget handed to the probe for fake-Playwright scenarios.
    ///
    /// This mirrors the smallest production budget (`browser_probe.rs` passes
    /// 60s; acceptance passes 120s) rather than a tighter test-only value.
    /// A negative scenario such as `draft_only_persistence` legitimately
    /// exhausts three full 3s polling windows (live token echo, post-reload
    /// persistence marker, post-reload token echo) plus the input-marker and
    /// recovery-transition waits, which is ~12s of pure waiting on an idle
    /// machine. A 12s budget therefore left no headroom for CI scheduling
    /// jitter and produced spurious `probe_infrastructure_failed:probe_timeout`
    /// failures instead of the persistence verdict under test.
    pub(super) const FAKE_PROBE_SCENARIO_BUDGET: Duration = Duration::from_secs(60);

    /// Wall-clock budget for tests that spawn a fake npm/npx/node child and
    /// assert the child's lifecycle: setup artifacts plus second-run
    /// idempotency, exit-failure JSON with its stderr tail, and reuse of the
    /// resolved `NODE_PATH`.
    ///
    /// These are not response-speed checks — each fake child exits in
    /// milliseconds. The previous 1–5s budgets left no headroom when two
    /// checkouts ran the suite concurrently, so a slow spawn surfaced as a
    /// spurious timeout instead of the behavior under test. Mirror the
    /// smallest production probe budget (`browser_probe.rs` passes 60s) and
    /// keep it finite so a hung child still fails rather than waiting forever.
    const FAKE_CHILD_PROCESS_BUDGET: Duration = Duration::from_secs(60);

    fn run_fake_probe_scenario(
        scenario: &str,
        options: BrowserInteractionProbeOptions,
    ) -> Option<BrowserInteractionObservation> {
        if !node_available() {
            eprintln!("skipping fake interaction probe scenario because node is unavailable");
            return None;
        }
        let dir = tempfile::tempdir().unwrap();
        let resolution = install_fake_playwright(dir.path(), scenario);
        write_test_availability_override_with_resolution(dir.path(), true, Some(&resolution));
        let (port, server) = spawn_probe_http_server()?;
        let run_dir = dir.path().join(".anvil/runs/fake-playwright");
        let path = run_dir.join("browser-interaction.json");
        let outcome = probe_browser_interaction_against_running_server_with_options(
            dir.path(),
            port,
            &run_dir,
            &path,
            FAKE_PROBE_SCENARIO_BUDGET,
            options,
        );
        let _ = server.join();
        outcome.observation().cloned()
    }

    #[test]
    fn observation_parses_token_echo_latency_and_reload_distinction() {
        let observation = observe_probe_value(json!({
            "ok": false,
            "status": "failed",
            "failure_kind": "token_echo_after_reload_only",
            "start_transition": true,
            "input_state_evaluated_after_start": true,
            "input_state_change": true,
            "text_entry": "entered",
            "typed_token": "anvil-note",
            "token_echoed": false,
            "echo_latency_ms": Value::Null,
            "token_echoed_after_reload": true,
            "token_echo_after_reload_latency_ms": 41,
            "text_input_state_change": true,
            "steps": [
                "surface_visible",
                "start_transition",
                "text_entry",
                "text_input_state_change",
                "token_echo_missing",
                "persistence_reload",
                "token_echoed_after_reload"
            ]
        }));

        assert!(!observation.ok);
        assert_eq!(observation.failure_kind, "token_echo_after_reload_only");
        assert!(!observation.token_echoed);
        assert_eq!(observation.echo_latency_ms, None);
        assert!(observation.token_echoed_after_reload);
        assert_eq!(observation.token_echo_after_reload_latency_ms, Some(41));
    }

    #[test]
    fn held_key_input_observes_player_x_and_makes_restart_judgeable() {
        let Some(observation) =
            run_fake_probe_scenario("held_input", BrowserInteractionProbeOptions::default())
        else {
            return;
        };

        assert!(observation.ok, "{observation:?}");
        assert!(observation.input_state_changed, "{observation:?}");
        assert!(
            observation
                .state_dimensions_changed
                .iter()
                .any(|dimension| dimension == "player_x"),
            "{observation:?}"
        );
        assert!(
            observation
                .steps
                .iter()
                .any(|step| step == "input_key_hold")
        );
        assert!(observation.recovery_transition_observed, "{observation:?}");
        assert!(
            observation.restart_hook_reachable_after_start,
            "{observation:?}"
        );
        assert_eq!(
            observation.input_dispatches,
            ["canvas/center click", "ArrowLeft keydown"]
        );
    }

    #[test]
    fn disabled_contract_primary_defers_to_text_entry_and_reaches_persistence() {
        let Some(observation) = run_fake_probe_scenario(
            "disabled_submit",
            BrowserInteractionProbeOptions {
                persistence_required: true,
                text_entry_required: true,
                token_echo_required: true,
            },
        ) else {
            return;
        };

        assert!(observation.ok, "{observation:?}");
        assert!(observation.token_echoed, "{observation:?}");
        assert_eq!(observation.persistence_after_reload, "preserved");
        assert!(
            observation.steps.iter().any(|step| step == "text_entry"),
            "{observation:?}"
        );
        assert!(
            observation
                .steps
                .iter()
                .any(|step| step == "persistence_reload"),
            "{observation:?}"
        );
        let persistence = observation
            .steps
            .iter()
            .position(|step| step == "persistence_reload")
            .expect("persistence reload step");
        let recovery = observation
            .steps
            .iter()
            .position(|step| step.starts_with("recovery_transition"))
            .expect("recovery observation step");
        assert!(persistence < recovery, "{observation:?}");
        assert!(
            observation
                .persistence_changed_dimensions
                .iter()
                .any(|dimension| dimension == "todos"),
            "{observation:?}"
        );
        assert!(
            observation
                .informational_failure_kinds
                .iter()
                .any(|kind| kind == "primary_start_control_disabled_before_text_entry"),
            "{observation:?}"
        );
    }

    #[test]
    fn draft_only_storage_does_not_satisfy_committed_persistence() {
        let Some(observation) = run_fake_probe_scenario(
            "draft_only_persistence",
            BrowserInteractionProbeOptions {
                persistence_required: true,
                text_entry_required: true,
                token_echo_required: false,
            },
        ) else {
            return;
        };

        assert!(!observation.ok, "{observation:?}");
        assert_eq!(
            observation.persistence_after_reload, "not_evaluated",
            "{observation:?}"
        );
        assert!(
            observation
                .failure_kind
                .starts_with("persistence_not_evaluated:"),
            "{observation:?}"
        );
        assert!(
            observation.persistence_changed_dimensions.is_empty(),
            "{observation:?}"
        );
    }

    #[test]
    fn non_successful_http_mutation_cannot_pass_optimistic_ui_acceptance() {
        let Some(observation) = run_fake_probe_scenario(
            "http_mutation_failure",
            BrowserInteractionProbeOptions {
                persistence_required: true,
                text_entry_required: true,
                token_echo_required: true,
            },
        ) else {
            return;
        };

        assert!(!observation.ok, "{observation:?}");
        assert_eq!(observation.failure_kind, "http_mutation_failed:POST:405");
        assert_eq!(
            observation.http_mutation_observations,
            [HttpMutationObservation {
                method: "POST".to_string(),
                status: 405,
                ok: false,
                url: "http://127.0.0.1/api/tasks".to_string(),
            }]
        );
    }

    #[test]
    fn normalized_interaction_json_preserves_text_entry_input_event() {
        let observation = observe_probe_value(json!({
            "ok": true,
            "status": "passed",
            "start_transition": true,
            "input_state_evaluated_after_start": true,
            "input_state_change": true,
            "state_changed": true,
            "text_entry": "entered",
            "text_input_state_change": true,
            "steps": [
                "surface_visible",
                "start_transition",
                "text_entry",
                "text_input_state_change",
                "input_state_change",
                "token_echoed"
            ]
        }));

        let value = interaction_observation_json(&observation);

        assert_eq!(
            value.get("input_event_observed").and_then(Value::as_bool),
            Some(true)
        );
    }

    #[test]
    fn token_echo_poll_accepts_debounced_preview() {
        let Some(observation) = run_fake_probe_scenario(
            "delayed",
            BrowserInteractionProbeOptions {
                persistence_required: true,
                text_entry_required: true,
                token_echo_required: true,
            },
        ) else {
            return;
        };

        assert!(observation.ok, "{observation:?}");
        assert!(observation.token_echoed, "{observation:?}");
        assert!(!observation.token_echoed_after_reload, "{observation:?}");
        let latency = observation.echo_latency_ms.expect("echo latency");
        assert!(
            (250..=3000).contains(&latency),
            "expected delayed echo latency inside poll window, got {latency}; {observation:?}"
        );
    }

    #[test]
    fn token_echo_only_after_reload_is_distinct_from_live_preview() {
        let Some(observation) = run_fake_probe_scenario(
            "reload_only",
            BrowserInteractionProbeOptions {
                persistence_required: true,
                text_entry_required: true,
                token_echo_required: true,
            },
        ) else {
            return;
        };

        assert!(!observation.ok, "{observation:?}");
        assert!(!observation.token_echoed, "{observation:?}");
        assert!(observation.token_echoed_after_reload, "{observation:?}");
        assert_eq!(observation.persistence_after_reload, "not_evaluated");
        assert!(
            observation
                .failure_kind
                .starts_with("persistence_not_evaluated:"),
            "{observation:?}"
        );
    }

    #[test]
    fn token_echo_missing_remains_false_after_full_window() {
        let Some(observation) = run_fake_probe_scenario(
            "never",
            BrowserInteractionProbeOptions {
                persistence_required: false,
                text_entry_required: true,
                token_echo_required: true,
            },
        ) else {
            return;
        };

        assert!(!observation.ok, "{observation:?}");
        assert!(!observation.token_echoed, "{observation:?}");
        assert_eq!(observation.echo_latency_ms, None);
        assert!(!observation.token_echoed_after_reload, "{observation:?}");
        assert_eq!(observation.failure_kind, "token_echo_missing");
        assert!(
            observation.duration_ms >= 3000,
            "probe should wait out the echo window before failing; {observation:?}"
        );
    }

    #[test]
    fn immediate_token_echo_still_passes() {
        let Some(observation) = run_fake_probe_scenario(
            "immediate",
            BrowserInteractionProbeOptions {
                persistence_required: false,
                text_entry_required: true,
                token_echo_required: true,
            },
        ) else {
            return;
        };

        assert!(observation.ok, "{observation:?}");
        assert!(observation.token_echoed, "{observation:?}");
        assert!(
            observation
                .cold_start_ms
                .is_some_and(|duration| duration < 1000),
            "{observation:?}"
        );
        assert!(
            observation
                .echo_latency_ms
                .is_some_and(|latency| latency <= 250),
            "{observation:?}"
        );
    }

    #[test]
    fn slow_first_navigation_is_warmup_telemetry_not_failure() {
        let Some(observation) = run_fake_probe_scenario(
            "slow_first_fast_after",
            BrowserInteractionProbeOptions {
                persistence_required: false,
                text_entry_required: true,
                token_echo_required: false,
            },
        ) else {
            return;
        };

        assert!(observation.ok, "{observation:?}");
        assert_eq!(observation.failure_kind, "");
        assert!(
            observation
                .cold_start_ms
                .is_some_and(|duration| duration >= 100),
            "{observation:?}"
        );
        assert!(
            observation
                .measured_navigation_ms
                .is_some_and(|duration| duration < 1000),
            "{observation:?}"
        );
    }

    #[test]
    fn warmup_exhaustion_is_app_route_unresponsive() {
        let Some(observation) = run_fake_probe_scenario(
            "never_responding_page",
            BrowserInteractionProbeOptions::default(),
        ) else {
            return;
        };

        assert!(!observation.ok, "{observation:?}");
        assert_eq!(observation.failure_kind, "app_route_unresponsive");
        assert!(
            observation
                .navigation_failure_kind
                .starts_with("probe_warmup_navigation_failed:"),
            "{observation:?}"
        );
        assert!(
            observation
                .cold_start_ms
                .is_some_and(|duration| duration >= 1900),
            "{observation:?}"
        );
    }

    #[test]
    fn measured_navigation_failure_after_warmup_is_app_route_unstable() {
        let Some(observation) = run_fake_probe_scenario(
            "measured_reload_fail",
            BrowserInteractionProbeOptions::default(),
        ) else {
            return;
        };

        assert!(!observation.ok, "{observation:?}");
        assert_eq!(observation.failure_kind, "app_route_unstable");
        assert!(
            observation
                .navigation_failure_kind
                .starts_with("probe_measured_navigation_failed:"),
            "{observation:?}"
        );
        assert!(observation.cold_start_ms.is_some(), "{observation:?}");
        assert!(
            observation.measured_navigation_ms.is_some(),
            "{observation:?}"
        );
    }

    #[test]
    fn taxonomy_no_control_transition_is_start_transition_missing() {
        let observation = observe_probe_value(json!({
            "ok": false,
            "status": "failed",
            "steps": ["surface_visible", "control_input_dispatched"],
            "state_changed": false,
            "failure_kind": "start_transition_missing"
        }));

        assert!(!observation.ok);
        assert_eq!(observation.failure_kind, "start_transition_missing");
    }

    #[test]
    fn taxonomy_input_missing_after_start_is_split_from_start_failure() {
        let observation = observe_probe_value(json!({
            "ok": false,
            "status": "failed",
            "start_transition": true,
            "input_state_evaluated_after_start": true,
            "input_state_change": false,
            "state_changed": false,
            "steps": [
                "surface_visible",
                "start_transition",
                "control_input_dispatched",
                "input_state_evaluated_after_start"
            ],
            "failure_kind": "start_transition_missing"
        }));

        assert!(!observation.ok);
        assert_eq!(
            observation.failure_kind,
            "input_state_change_missing_after_start"
        );
    }

    #[test]
    fn canvas_blank_snapshots_are_preserved_as_app_failure() {
        let observation = observe_probe_value(json!({
            "ok": false,
            "status": "failed",
            "start_transition": true,
            "input_state_evaluated_after_start": true,
            "input_state_change": true,
            "state_changed": true,
            "has_canvas": true,
            "steps": [
                "surface_visible",
                "start_transition",
                "control_input_dispatched",
                "input_state_evaluated_after_start",
                "input_state_change"
            ],
            "canvas_snapshots": [
                {
                    "name": "before_start",
                    "canvas_count": 1,
                    "blank_canvas_count": 1,
                    "canvas_blank": true,
                    "pixel_hashes": ["811c9dc5"]
                },
                {
                    "name": "after_start",
                    "canvas_count": 1,
                    "blank_canvas_count": 1,
                    "canvas_blank": true,
                    "pixel_hashes": ["811c9dc5"]
                },
                {
                    "name": "after_inputs",
                    "canvas_count": 1,
                    "blank_canvas_count": 1,
                    "canvas_blank": true,
                    "pixel_hashes": ["811c9dc5"]
                }
            ],
            "canvas_blank_before_start": true,
            "canvas_blank_after_start": true,
            "canvas_blank_after_inputs": true,
            "failure_kind": "canvas_blank"
        }));

        assert!(!observation.ok);
        assert_eq!(observation.failure_kind, "canvas_blank");
        assert_eq!(observation.canvas_blank_before_start, Some(true));
        assert_eq!(observation.canvas_blank_after_start, Some(true));
        assert_eq!(observation.canvas_blank_after_inputs, Some(true));
        assert_eq!(observation.canvas_snapshots.len(), 3);
        let value = interaction_observation_json(&observation);
        assert_eq!(
            value
                .get("canvas_blank_after_start")
                .and_then(Value::as_bool),
            Some(true)
        );
    }

    #[test]
    fn canvas_non_redraw_preserves_contract_change_and_visible_failure() {
        let observation = observe_probe_value(json!({
            "ok": false,
            "status": "failed",
            "start_transition": true,
            "input_state_evaluated_after_start": true,
            "input_state_change": false,
            "input_contract_state_change": true,
            "state_changed": false,
            "canvas_not_redrawn_after_start": true,
            "state_dimensions_changed": ["player_x"],
            "informational_failure_kinds": ["canvas_not_redrawn_after_start"],
            "steps": [
                "surface_visible",
                "start_transition",
                "control_input_dispatched",
                "input_key_hold",
                "input_state_evaluated_after_start",
                "input_contract_state_change",
                "canvas_not_redrawn_after_start",
                "recovery_transition"
            ],
            "recovery_transition": true,
            "failure_kind": "input_state_change_missing_after_start"
        }));

        assert!(!observation.ok);
        assert!(!observation.input_state_changed);
        assert!(observation.input_contract_state_changed);
        assert!(observation.canvas_not_redrawn_after_start);
        assert_eq!(observation.state_dimensions_changed, ["player_x"]);
        assert!(observation.recovery_transition_observed);
        let projected = interaction_observation_json(&observation);
        assert_eq!(
            projected
                .get("canvas_not_redrawn_after_start")
                .and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            projected
                .get("input_contract_state_change")
                .and_then(Value::as_bool),
            Some(true)
        );
    }

    #[test]
    fn taxonomy_input_not_evaluated_after_start_is_distinct() {
        let observation = observe_probe_value(json!({
            "ok": false,
            "status": "failed",
            "start_transition": true,
            "input_state_evaluated_after_start": false,
            "steps": ["surface_visible", "start_transition"],
            "failure_kind": "browser_interaction_failed"
        }));

        assert!(!observation.ok);
        assert_eq!(
            observation.failure_kind,
            "input_state_change_not_evaluated_after_start"
        );
    }

    #[test]
    fn taxonomy_startless_input_state_change_passes_generic_interaction() {
        let observation = observe_probe_value(json!({
            "ok": true,
            "status": "passed",
            "start_transition": false,
            "start_control_found": false,
            "input_state_change": true,
            "state_changed": true,
            "surface_visible": true,
            "steps": [
                "surface_visible",
                "control_input_dispatched",
                "input_state_change"
            ],
            "input_dispatches": ["direct text input"],
            "input_before_marker": "draft:",
            "input_after_marker": "draft:anvil probe input"
        }));

        assert!(observation.ok, "{observation:?}");
        assert!(!observation.start_control_found);
        assert!(observation.input_state_changed);
        assert!(
            !observation
                .steps
                .iter()
                .any(|step| step == "start_transition")
        );
        assert_eq!(observation.failure_kind, "");
    }

    #[test]
    fn contract_mode_pass_uses_state_json_markers() {
        let observation = observe_probe_value(json!({
            "ok": true,
            "status": "passed",
            "probe_mode": "contract",
            "contract_hook_status": "usable",
            "start_transition": true,
            "input_state_evaluated_after_start": true,
            "input_state_change": true,
            "state_changed": true,
            "steps": [
                "surface_visible",
                "start_transition",
                "control_input_dispatched",
                "input_state_evaluated_after_start",
                "input_state_change"
            ],
            "before_marker": "{\"states\":[{\"state\":{\"screen\":\"menu\"}}]}",
            "after_marker": "{\"states\":[{\"state\":{\"screen\":\"running\"}}]}",
            "input_before_marker": "{\"states\":[{\"state\":{\"player\":20}}]}",
            "input_after_marker": "{\"states\":[{\"state\":{\"player\":15}}]}",
            "state_dimensions_changed": ["player"],
            "contract_hooks": {
                "usable": true,
                "primary_present": true,
                "restart_present": true,
                "valid_state_count": 1
            }
        }));

        assert!(observation.ok, "{observation:?}");
        assert_eq!(observation.probe_mode, "contract");
        assert_eq!(observation.contract_hook_status, "usable");
        assert!(observation.input_state_changed);
        assert_eq!(observation.state_dimensions_changed, vec!["player"]);
    }

    #[test]
    fn heuristic_hook_absent_fallback_records_candidate_table_and_primary_info() {
        let observation = observe_probe_value(json!({
            "ok": true,
            "status": "passed",
            "probe_mode": "heuristic",
            "contract_hook_status": "primary_missing",
            "start_transition": true,
            "primary_start_transition": false,
            "input_state_evaluated_after_start": true,
            "input_state_change": true,
            "state_changed": true,
            "candidate_table": [
                {"rank": 1, "index": 0, "text_excerpt": "", "changed": false},
                {"rank": 2, "index": 1, "text_excerpt": "Start", "changed": true}
            ],
            "input_dispatches": [
                "canvas/center click",
                "ArrowLeft keydown",
                "ArrowRight keydown",
                "Space keydown"
            ],
            "informational_failure_kinds": ["primary_start_transition_missing"],
            "steps": [
                "surface_visible",
                "start_transition",
                "control_input_dispatched",
                "input_state_evaluated_after_start",
                "input_state_change"
            ]
        }));

        assert!(observation.ok, "{observation:?}");
        assert_eq!(observation.probe_mode, "heuristic");
        assert_eq!(observation.contract_hook_status, "primary_missing");
        assert_eq!(observation.candidate_table.len(), 2);
        assert!(!observation.candidate_table[0].changed);
        assert!(observation.candidate_table[1].changed);
        assert_eq!(
            observation.informational_failure_kinds,
            vec!["primary_start_transition_missing".to_string()]
        );
    }

    #[test]
    fn todo_shaped_contract_fixture_passes_same_interaction_contract() {
        let observation = observe_probe_value(json!({
            "ok": true,
            "status": "passed",
            "probe_mode": "contract",
            "contract_hook_status": "usable",
            "start_transition": true,
            "input_state_evaluated_after_start": true,
            "input_state_change": true,
            "state_changed": true,
            "steps": [
                "surface_visible",
                "start_transition",
                "control_input_dispatched",
                "input_state_evaluated_after_start",
                "input_state_change"
            ],
            "before_marker": "{\"states\":[{\"state\":{\"todos\":0,\"filter\":\"all\"}}]}",
            "after_marker": "{\"states\":[{\"state\":{\"todos\":1,\"filter\":\"all\"}}]}",
            "input_before_marker": "{\"states\":[{\"state\":{\"todos\":1,\"filter\":\"all\"}}]}",
            "input_after_marker": "{\"states\":[{\"state\":{\"todos\":1,\"filter\":\"active\"}}]}"
        }));

        assert!(observation.ok, "{observation:?}");
        assert_eq!(observation.probe_mode, "contract");
        assert!(observation.input_state_changed);
    }

    #[test]
    #[cfg(unix)]
    fn setup_interaction_probe_provisions_managed_dir_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("workspace");
        let home = dir.path().join("home");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let tool_dir = managed_interaction_probe_tool_dir(&home);
        let managed_node_modules = tool_dir.join("node_modules");
        let capture = dir.path().join("commands.log");

        let fake_npm = dir.path().join("fake-npm.sh");
        let npm_script = format!(
            r#"#!/bin/sh
echo "npm|$(pwd)|$*" >> "{capture}"
if [ "$1" = "install" ] && [ "$2" = "playwright" ]; then
  mkdir -p node_modules/playwright
  printf 'module.exports = {{}};\n' > node_modules/playwright/index.js
  printf '{{"version":"29.1.0"}}\n' > node_modules/playwright/package.json
  exit 0
fi
if [ "$1" = "root" ] && [ "$2" = "-g" ]; then
  echo "/not/used/global/node_modules"
  exit 0
fi
exit 2
"#,
            capture = capture.display(),
        );
        crate::exec_fixture::stage(&fake_npm, Some(&npm_script), "755");
        let fake_npx = dir.path().join("fake-npx.sh");
        let npx_script = format!(
            r#"#!/bin/sh
echo "npx|$(pwd)|$*" >> "{capture}"
if [ "$1" = "playwright" ] && [ "$2" = "install" ] && [ "$3" = "chromium" ]; then
  printf 'chromium\n' > chromium-installed
  exit 0
fi
exit 2
"#,
            capture = capture.display(),
        );
        crate::exec_fixture::stage(&fake_npx, Some(&npx_script), "755");
        let fake_node = dir.path().join("fake-node.sh");
        let node_script = format!(
            r#"#!/bin/sh
echo "node|$(pwd)|NODE_PATH=${{NODE_PATH}}|$*" >> "{capture}"
if [ "$1" = "-e" ] && [ -f "${{NODE_PATH}}/playwright/index.js" ]; then
  echo '{{"path":"'{managed}'/playwright/index.js","version":"29.1.0"}}'
  exit 0
fi
exit 1
"#,
            capture = capture.display(),
            managed = managed_node_modules.display(),
        );
        crate::exec_fixture::stage(&fake_node, Some(&node_script), "755");

        let mut progress = Vec::new();
        let report = setup_interaction_probe_with_programs(
            &root,
            fake_node.as_os_str(),
            fake_npm.as_os_str(),
            fake_npx.as_os_str(),
            &home,
            FAKE_CHILD_PROCESS_BUDGET,
            |line| progress.push(line.to_string()),
        )
        .unwrap();

        assert!(report.installed, "{report:?}");
        assert_eq!(report.resolution.location, "managed_interaction_probe");
        assert_eq!(report.resolution.version, "29.1.0");
        assert!(tool_dir.join("package.json").is_file());
        assert!(tool_dir.join("chromium-installed").is_file());
        let canonical_tool_dir = std::fs::canonicalize(&tool_dir).unwrap();
        let capture_text = std::fs::read_to_string(&capture).unwrap();
        assert!(
            capture_text.contains(&format!(
                "npm|{}|install playwright",
                canonical_tool_dir.display()
            )),
            "{capture_text}"
        );
        assert!(
            capture_text.contains(&format!(
                "npx|{}|playwright install chromium",
                canonical_tool_dir.display()
            )),
            "{capture_text}"
        );
        assert!(
            progress
                .iter()
                .any(|line| line.contains("npm install playwright")),
            "{progress:?}"
        );

        let before_second_run = std::fs::read_to_string(&capture).unwrap();
        let second = setup_interaction_probe_with_programs(
            &root,
            fake_node.as_os_str(),
            fake_npm.as_os_str(),
            fake_npx.as_os_str(),
            &home,
            FAKE_CHILD_PROCESS_BUDGET,
            |_| {},
        )
        .unwrap();
        assert!(!second.installed, "{second:?}");
        let after_second_run = std::fs::read_to_string(&capture).unwrap();
        assert_eq!(
            before_second_run.matches("npm|").count(),
            after_second_run.matches("npm|").count(),
            "{after_second_run}"
        );
        assert_eq!(
            before_second_run.matches("npx|").count(),
            after_second_run.matches("npx|").count(),
            "{after_second_run}"
        );

        let availability = playwright_availability_from_programs_with_home(
            &root,
            fake_node.as_os_str(),
            fake_npm.as_os_str(),
            None,
            Some(&home),
        );
        let ProbeAvailability::Available(resolution) = availability else {
            panic!("expected managed resolver after setup");
        };
        assert_eq!(resolution.location, "managed_interaction_probe");
        assert_eq!(
            resolution.node_path.as_deref(),
            Some(managed_node_modules.to_string_lossy().as_ref())
        );
    }

    #[test]
    fn failure_observation_preserves_latest_probe_stage_marker() {
        let dir = tempfile::tempdir().unwrap();
        let evidence_path = dir.path().join("browser-interaction.json");
        let script_path = dir.path().join("browser-interaction-probe.cjs");

        let observation = failure_observation(
            dir.path(),
            &evidence_path,
            &script_path,
            34001,
            Instant::now(),
            "probe_command_failed",
            "{\"stage\":\"resolving\"}\n{\"stage\":\"navigating\"}",
            "",
            "",
            "{\"stage\":\"resolving\"}\n{\"stage\":\"navigating\"}",
            "",
            true,
            true,
            None,
        );

        assert_eq!(observation.stage, "navigating");
        assert_eq!(
            observation.failure_kind,
            "probe_infrastructure_failed:probe_command_failed"
        );
    }

    #[test]
    #[cfg(unix)]
    fn script_exit_failure_merges_stdout_json_error_and_stderr_tail() {
        let dir = tempfile::tempdir().unwrap();
        let fake_node = dir.path().join("fake-node.sh");
        crate::exec_fixture::stage(
            &fake_node,
            Some(
                r#"#!/bin/sh
echo '{"stage":"resolving"}' >&2
echo '{"stage":"launching"}' >&2
echo '{"stage":"navigating"}' >&2
for i in $(seq 1 25); do echo "stderr line $i" >&2; done
printf '%s\n' '{"ok":false,"status":"failed","stage":"navigating","failure_kind":"probe_script_error","error":"page.goto: net::ERR_CONNECTION_REFUSED at http://127.0.0.1:34001/","before_marker":"menu","after_marker":"menu","duration_ms":13}'
exit 1
"#,
            ),
            "755",
        );

        write_test_availability_override(dir.path(), true);
        write_test_node_program_override(dir.path(), &fake_node);
        let run_dir = dir.path().join(".anvil/runs/stdout-json");
        let path = run_dir.join("browser-interaction.json");
        let outcome = probe_browser_interaction_against_running_server(
            dir.path(),
            34001,
            &run_dir,
            &path,
            FAKE_CHILD_PROCESS_BUDGET,
        );
        let observation = outcome.observation().expect("observation");

        assert!(!observation.ok, "{observation:?}");
        assert!(
            observation.error.contains("net::ERR_CONNECTION_REFUSED"),
            "{observation:?}"
        );
        assert_eq!(observation.stage, "navigating");
        assert_eq!(observation.before_marker, "menu");
        let text = std::fs::read_to_string(&path).unwrap();
        let value = serde_json::from_str::<Value>(&text).unwrap();
        let stderr_excerpt = value
            .get("stderr_excerpt")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(text.contains("net::ERR_CONNECTION_REFUSED"), "{text}");
        assert!(text.contains("\"stderr_excerpt\""), "{text}");
        assert!(stderr_excerpt.starts_with("stderr line 6"), "{text}");
        assert!(stderr_excerpt.contains("stderr line 25"), "{text}");
    }

    #[test]
    #[cfg(unix)]
    fn resolved_node_path_is_reused_by_probe_child() {
        let dir = tempfile::tempdir().unwrap();
        let tool_dir = dir.path().join("tools-node-path");
        std::fs::create_dir_all(&tool_dir).unwrap();
        let capture = dir.path().join("node-env.log");
        let fake_node = dir.path().join("fake-node.sh");
        let node_script = format!(
            r#"#!/bin/sh
echo "NODE_PATH=${{NODE_PATH}}" >> "{capture}"
if [ "$1" = "-e" ]; then
  if [ "${{NODE_PATH}}" = "{tool_dir}" ]; then
    echo "{tool_dir}/playwright/index.js"
    exit 0
  fi
  exit 1
fi
cat > "$3" <<'JSON'
{{"ok":true,"status":"passed","interaction_success":true,"interaction_performed":true,"input_event_observed":true,"start_transition":true,"input_state_evaluated_after_start":true,"state_changed":true,"stage":"observing","steps":["surface_visible","start_transition","control_input_dispatched","input_state_evaluated_after_start","input_state_change"],"before_marker":"menu","after_marker":"running"}}
JSON
exit 0
"#,
            capture = capture.display(),
            tool_dir = tool_dir.display(),
        );
        crate::exec_fixture::stage(&fake_node, Some(&node_script), "755");

        let availability = playwright_availability_from_programs(
            dir.path(),
            fake_node.as_os_str(),
            OsStr::new("/no/such/npm"),
            Some(tool_dir.clone()),
        );
        let ProbeAvailability::Available(resolution) = availability else {
            panic!("expected fake resolver to find playwright");
        };
        assert_eq!(
            resolution.node_path.as_deref(),
            Some(tool_dir.to_string_lossy().as_ref())
        );
        write_test_node_program_override(dir.path(), &fake_node);
        write_test_availability_override_with_resolution(dir.path(), true, Some(&resolution));

        let run_dir = dir.path().join(".anvil/runs/test");
        let path = run_dir.join("browser-interaction.json");
        let outcome = probe_browser_interaction_against_running_server(
            dir.path(),
            34001,
            &run_dir,
            &path,
            FAKE_CHILD_PROCESS_BUDGET,
        );

        assert!(
            outcome
                .observation()
                .is_some_and(|observation| observation.ok)
        );
        let capture_text = std::fs::read_to_string(capture).unwrap();
        assert!(
            capture_text
                .lines()
                .any(|line| line == format!("NODE_PATH={}", tool_dir.display())),
            "{capture_text}"
        );
    }
}
