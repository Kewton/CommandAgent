//! Opt-in source/config snapshot at the automatic Recovery treatment boundary.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use serde::Serialize;
use sha2::{Digest, Sha256};

const EXCLUDED_DIRECTORIES: &[&str] = &[
    ".anvil",
    ".cache",
    ".commandagent",
    ".commandagent-eval-home",
    ".commandagent-eval-tmp",
    ".commandagent-state",
    ".git",
    ".goal-verify-baseline",
    ".mypy_cache",
    ".next",
    ".nox",
    ".pytest_cache",
    ".ruff_cache",
    ".tox",
    ".turbo",
    ".venv",
    "__pycache__",
    "build",
    "coverage",
    "dist",
    "htmlcov",
    "node_modules",
    "out",
    "target",
    "venv",
];
const SENSITIVE_NAMES: &[&str] = &[
    ".env",
    ".npmrc",
    ".pypirc",
    "credentials",
    "credentials.json",
];
/// A fixed bound for copying one executable; the bounded runner stops the child at it.
const COPY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecoveryBoundarySnapshot {
    pub(crate) workspace_relative_path: String,
    pub(crate) file_count: usize,
    pub(crate) total_bytes: u64,
    pub(crate) snapshot_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecoveryRestoreReport {
    pub(crate) restored_file_count: usize,
    pub(crate) removed_file_count: usize,
    pub(crate) snapshot_sha256: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct RecoveryArtifactDelta {
    pub(crate) changed_paths: Vec<String>,
    pub(crate) added_paths: Vec<String>,
    pub(crate) removed_paths: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct RecoveryTreatmentDelta {
    pub(crate) product: RecoveryArtifactDelta,
    pub(crate) runtime_evidence: RecoveryArtifactDelta,
}

pub(crate) fn capture_for_transaction(
    root: &Path,
    recovery_attempt: u8,
) -> anyhow::Result<RecoveryBoundarySnapshot> {
    capture(root, recovery_attempt)
}

pub(crate) fn current_source_sha256(root: &Path) -> anyhow::Result<String> {
    let root = root
        .canonicalize()
        .context("Recovery source workspace root is unavailable")?;
    let mut files = Vec::new();
    collect_files(&root, &root, &mut files)?;
    content_sha256(&root, &files)
}

/// Per-file evidence uses exactly the source snapshot's confinement and private
/// file exclusions. It supplements, and never substitutes for, its digest gate.
pub(crate) fn source_file_sha256(root: &Path) -> anyhow::Result<BTreeMap<String, String>> {
    files_by_relative_path(root)?
        .into_iter()
        .map(|(relative, path)| {
            Ok((
                display_relative(&relative),
                format!("{:x}", Sha256::digest(std::fs::read(path)?)),
            ))
        })
        .collect()
}

/// Source file paths under the same confinement and exclusions as the source
/// snapshot. Callers choose by name before opening any file.
pub(crate) fn source_file_paths(root: &Path) -> anyhow::Result<BTreeMap<String, PathBuf>> {
    Ok(files_by_relative_path(root)?
        .into_iter()
        .map(|(relative, path)| (display_relative(&relative), path))
        .collect())
}

/// Hash source/config state while ignoring runtime evidence emitted by a
/// read-only Recovery observation. Evidence is intentionally retained in the
/// observation workspace for audit, but it must not make an otherwise
/// read-only check look like a source edit.
pub(crate) fn current_preflight_source_sha256(
    root: &Path,
    allowed_generated_paths: &[String],
) -> anyhow::Result<String> {
    let root = root
        .canonicalize()
        .context("Recovery preflight workspace root is unavailable")?;
    for allowed in allowed_generated_paths {
        if root.join(allowed).is_dir() {
            bail!("Recovery generated output is a directory: {allowed}");
        }
    }
    let mut files = Vec::new();
    collect_files(&root, &root, &mut files)?;
    files.retain(|path| {
        let Ok(relative) = path.strip_prefix(&root) else {
            return true;
        };
        let is_evidence = relative
            .components()
            .next()
            .is_some_and(|component| component.as_os_str() == "evidence");
        let is_allowed_generated = allowed_generated_paths
            .iter()
            .any(|allowed| relative == Path::new(allowed));
        !is_evidence && !is_allowed_generated
    });
    content_sha256(&root, &files)
}

pub(crate) fn restore_transaction(
    root: &Path,
    snapshot: &RecoveryBoundarySnapshot,
) -> anyhow::Result<RecoveryRestoreReport> {
    let root = root
        .canonicalize()
        .context("Recovery transaction workspace root is unavailable")?;
    let snapshot_root = root.join(&snapshot.workspace_relative_path);
    let snapshot_root = snapshot_root
        .canonicalize()
        .context("Recovery transaction snapshot is unavailable")?;
    let transaction_root = root.join(".commandagent/recovery-boundaries");
    if !snapshot_root.starts_with(&transaction_root) {
        bail!("Recovery transaction snapshot escaped the evidence namespace");
    }
    sync_source_tree(&root, &snapshot_root)
}

#[cfg(test)]
pub(crate) fn prepare_treatment(
    root: &Path,
    snapshot: &RecoveryBoundarySnapshot,
    recovery_attempt: u8,
) -> anyhow::Result<PathBuf> {
    let run_key = recovery_run_key(root);
    prepare_runtime_workspace(
        root,
        snapshot,
        PathBuf::from(format!(
            ".commandagent/recovery-treatments/attempt-{recovery_attempt}/workspace"
        )),
        run_key.as_deref(),
    )
}

pub(crate) fn prepare_treatment_with_events(
    root: &Path,
    snapshot: &RecoveryBoundarySnapshot,
    recovery_attempt: u8,
    events_path: Option<&Path>,
) -> anyhow::Result<PathBuf> {
    let run_key = events_path
        .and_then(crate::planner::profiles::python_cli::runtime::run_key_for_events_file);
    prepare_runtime_workspace(
        root,
        snapshot,
        PathBuf::from(format!(
            ".commandagent/recovery-treatments/attempt-{recovery_attempt}/workspace"
        )),
        run_key.as_deref(),
    )
}

#[cfg(test)]
pub(crate) fn prepare_preflight_observation(
    root: &Path,
    snapshot: &RecoveryBoundarySnapshot,
    observation_attempt: u8,
) -> anyhow::Result<PathBuf> {
    let run_key = recovery_run_key(root);
    prepare_runtime_workspace(
        root,
        snapshot,
        PathBuf::from(format!(
            ".commandagent/recovery-observations/attempt-{observation_attempt}/workspace"
        )),
        run_key.as_deref(),
    )
}

pub(crate) fn prepare_preflight_observation_with_events(
    root: &Path,
    snapshot: &RecoveryBoundarySnapshot,
    observation_attempt: u8,
    events_path: Option<&Path>,
) -> anyhow::Result<PathBuf> {
    let run_key = events_path
        .and_then(crate::planner::profiles::python_cli::runtime::run_key_for_events_file);
    prepare_runtime_workspace(
        root,
        snapshot,
        PathBuf::from(format!(
            ".commandagent/recovery-observations/attempt-{observation_attempt}/workspace"
        )),
        run_key.as_deref(),
    )
}

fn prepare_runtime_workspace(
    root: &Path,
    snapshot: &RecoveryBoundarySnapshot,
    relative: PathBuf,
    run_key: Option<&str>,
) -> anyhow::Result<PathBuf> {
    let root = root
        .canonicalize()
        .context("Recovery treatment workspace root is unavailable")?;
    let snapshot_root = root.join(&snapshot.workspace_relative_path);
    let treatment = root.join(&relative);
    if treatment.exists() {
        bail!("Recovery treatment workspace already exists");
    }
    copy_source_tree(&snapshot_root, &treatment)?;
    carry_cli_case_binding(&root, &treatment, run_key)?;
    for runtime in [
        "node_modules",
        ".goal-verify-tools",
        ".venv",
        "venv",
        "target",
    ] {
        let source = root.join(runtime);
        if !source.exists() {
            continue;
        }
        let destination = treatment.join(runtime);
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent)?;
        }
        symlink_directory(&source, &destination)?;
    }
    #[cfg(test)]
    {
        // Carry the existing browser test transport into disposable observers.
        // This keeps fixture contract ports independent of actual test sockets.
        let relative = ".anvil/evidence/browser-probe-command.json";
        if root.join(relative).is_file() {
            let target = treatment.join(relative);
            std::fs::create_dir_all(target.parent().expect("probe input parent"))?;
            copy_file(&root.join(relative), &target)?;
        }
    }
    Ok(treatment)
}

#[cfg(test)]
pub(crate) fn promote_treatment(
    root: &Path,
    treatment: &Path,
) -> anyhow::Result<RecoveryRestoreReport> {
    promote_treatment_for_profile(root, treatment, None, "python-cli")
}

pub(crate) fn promote_treatment_for_profile(
    root: &Path,
    treatment: &Path,
    events_path: Option<&Path>,
    profile: &str,
) -> anyhow::Result<RecoveryRestoreReport> {
    let root = root
        .canonicalize()
        .context("Recovery promotion workspace root is unavailable")?;
    let treatment = treatment
        .canonicalize()
        .context("Recovery treatment workspace is unavailable")?;
    let treatment_namespace = root.join(".commandagent/recovery-treatments");
    if !treatment.starts_with(&treatment_namespace) {
        bail!("Recovery treatment workspace escaped the evidence namespace");
    }
    let report = sync_source_tree(&root, &treatment)?;
    let resolved_profile = crate::planner::extension_profiles::find(profile)
        .and_then(|found| found.base_profile)
        .unwrap_or(profile);
    let profile_id = crate::planner::profile::ProfileId::parse(resolved_profile);
    if matches!(
        profile_id,
        crate::planner::profile::ProfileId::PythonCli | crate::planner::profile::ProfileId::Cli
    ) {
        promote_python_cli_evidence(&root, &treatment, events_path);
    }
    Ok(report)
}

const PYTHON_CLI_EVIDENCE_RECORDS: [&str; 5] = [
    "cli-assurance.json",
    "cli-probe.json",
    "help-binding.json",
    "cli-case-binding.json",
    "python-cli-behavior.json",
];

fn promote_python_cli_evidence(root: &Path, treatment: &Path, events_path: Option<&Path>) {
    if root.join("cli/main.py").is_file() || treatment.join("cli/main.py").is_file() {
        return;
    }
    let _ = crate::tools::host_write::remove_file(
        root,
        &root.join("evidence/cli-assurance.json"),
        "recovery_evidence",
    );
    let main_dir = root.join(".commandagent/evidence");
    let treatment_dir = treatment.join(".commandagent/evidence");
    let run_key = events_path
        .and_then(crate::planner::profiles::python_cli::runtime::run_key_for_events_file);
    let promotable = run_key
        .as_deref()
        .is_some_and(|run_key| python_cli_evidence_promotable(treatment, run_key, events_path));
    if !promotable {
        for name in PYTHON_CLI_EVIDENCE_RECORDS {
            let _ = std::fs::remove_file(main_dir.join(name));
        }
        return;
    }
    let run_key = run_key.as_deref().unwrap_or_default();
    for name in PYTHON_CLI_EVIDENCE_RECORDS {
        let source = treatment_dir.join(name);
        let target = main_dir.join(name);
        let valid = source.is_file() && python_cli_record_matches_run_key(&source, name, run_key);
        if valid {
            if let Some(parent) = target.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if std::fs::copy(&source, &target).is_err() {
                let _ = std::fs::remove_file(&target);
            } else if let Ok(metadata) = std::fs::metadata(&source) {
                let _ = std::fs::set_permissions(&target, metadata.permissions());
            }
        } else {
            let _ = std::fs::remove_file(&target);
        }
    }
}

fn python_cli_evidence_promotable(
    treatment: &Path,
    run_key: &str,
    events_path: Option<&Path>,
) -> bool {
    let summary_path = treatment.join(".commandagent/evidence/cli-assurance.json");
    let Ok(bytes) = std::fs::read(summary_path) else {
        return false;
    };
    let Ok(summary) = serde_json::from_slice::<
        crate::planner::profiles::python_cli::runtime::CliCheckSummary,
    >(&bytes) else {
        return false;
    };
    if summary.run_key.as_deref() != Some(run_key) {
        return false;
    }
    let Some(expected) = summary.content_sha256.as_deref() else {
        return false;
    };
    let Some(actual) =
        crate::planner::profiles::python_cli::runtime::program_readme_sha256(treatment)
    else {
        return false;
    };
    if expected != actual {
        return false;
    }
    let Some((event_status, event_reasons)) = latest_final_acceptance_probe(events_path) else {
        return false;
    };
    if event_status == summary.assurance.behavior_status() {
        return true;
    }
    if event_status == "partial"
        && summary.assurance == crate::planner::profiles::python_cli::runtime::CliAssurance::Failed
        && summary.reasons.iter().any(|reason| {
            reason
                == crate::planner::profiles::python_cli::runtime::CLI_USAGE_EXAMPLE_MISSING_REASON
                || reason
                    == crate::planner::profiles::python_cli::runtime::CLI_USAGE_EXAMPLE_UNREADABLE_REASON
        })
    {
        return true;
    }
    event_status == "partial"
        && summary.assurance == crate::planner::profiles::python_cli::runtime::CliAssurance::Full
        && !event_reasons
            .iter()
            .any(|reason| is_cli_summary_failure_reason(reason))
}

fn is_cli_summary_failure_reason(reason: &str) -> bool {
    reason.starts_with("required_check_not_run:")
        || reason.starts_with("cli_output_claims:")
        || reason.starts_with("cli_case_binding")
        || reason.starts_with("cli_probe_")
        || reason.starts_with("help_binding")
        || reason.starts_with("cli_usage_example_")
        || reason.starts_with("README lines not verified:")
}

fn python_cli_record_matches_run_key(path: &Path, name: &str, run_key: &str) -> bool {
    if name == "help-binding.json" || name == "python-cli-behavior.json" {
        return true;
    }
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return false;
    };
    let recorded = if name == "cli-probe.json" {
        value.pointer("/binding/run_key")
    } else {
        value.get("run_key")
    };
    recorded.and_then(serde_json::Value::as_str) == Some(run_key)
}

fn latest_final_acceptance_probe(events_path: Option<&Path>) -> Option<(String, Vec<String>)> {
    let text = std::fs::read_to_string(events_path?).ok()?;
    text.lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find_map(|event| {
            (event.get("event").and_then(serde_json::Value::as_str)
                == Some("ultra_final_acceptance"))
            .then(|| {
                let status = event
                    .get("profile_behavior_probe_status")
                    .and_then(serde_json::Value::as_str)?
                    .to_string();
                let reasons = event
                    .get("profile_behavior_probe_reasons")
                    .and_then(serde_json::Value::as_array)
                    .map(|values| {
                        values
                            .iter()
                            .filter_map(serde_json::Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                Some((status, reasons))
            })
            .flatten()
        })
}

pub(crate) fn retain_control(
    root: &Path,
    snapshot: &RecoveryBoundarySnapshot,
) -> anyhow::Result<RecoveryRestoreReport> {
    if current_source_sha256(root)? == snapshot.snapshot_sha256 {
        return Ok(RecoveryRestoreReport {
            restored_file_count: 0,
            removed_file_count: 0,
            snapshot_sha256: snapshot.snapshot_sha256.clone(),
        });
    }
    restore_transaction(root, snapshot)
}

pub(crate) fn treatment_delta(
    root: &Path,
    snapshot: &RecoveryBoundarySnapshot,
    treatment: &Path,
) -> anyhow::Result<RecoveryTreatmentDelta> {
    let root = root
        .canonicalize()
        .context("Recovery delta workspace root is unavailable")?;
    let before = root.join(&snapshot.workspace_relative_path);
    let before = before
        .canonicalize()
        .context("Recovery delta boundary snapshot is unavailable")?;
    let treatment = treatment
        .canonicalize()
        .context("Recovery delta treatment workspace is unavailable")?;
    if !before.starts_with(root.join(".commandagent/recovery-boundaries"))
        || !treatment.starts_with(root.join(".commandagent/recovery-treatments"))
    {
        bail!("Recovery delta workspace escaped its evidence namespace");
    }
    let before_files = files_by_relative_path(&before)?;
    let after_files = files_by_relative_path(&treatment)?;
    let mut delta = RecoveryTreatmentDelta::default();
    for (relative, before_path) in &before_files {
        let target = delta_bucket(&mut delta, relative);
        match after_files.get(relative) {
            Some(after_path) if !same_file_bytes(before_path, after_path)? => {
                target.changed_paths.push(display_relative(relative));
            }
            None => target.removed_paths.push(display_relative(relative)),
            Some(_) => {}
        }
    }
    for relative in after_files.keys() {
        if !before_files.contains_key(relative) {
            delta_bucket(&mut delta, relative)
                .added_paths
                .push(display_relative(relative));
        }
    }
    Ok(delta)
}

fn delta_bucket<'a>(
    delta: &'a mut RecoveryTreatmentDelta,
    relative: &Path,
) -> &'a mut RecoveryArtifactDelta {
    if relative
        .components()
        .next()
        .is_some_and(|component| component.as_os_str() == "evidence")
    {
        &mut delta.runtime_evidence
    } else {
        &mut delta.product
    }
}

fn same_file_bytes(left: &Path, right: &Path) -> anyhow::Result<bool> {
    let left_metadata = left.metadata()?;
    let right_metadata = right.metadata()?;
    if left_metadata.len() != right_metadata.len() {
        return Ok(false);
    }
    Ok(std::fs::read(left)? == std::fs::read(right)?)
}

fn display_relative(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Copies one file without keeping a descriptor open for writing on `target` in this process.
///
/// This process starts children; a child forked while such a descriptor is open inherits it until
/// its own exec, and an exec of `target` in that window fails with `ETXTBSY` (Issue #1045, as
/// #1025 and #1029). An executable is therefore copied by `/bin/cp`, through the shared bounded
/// runner, in a process of its own; a file without an execute bit is never exec'd, so `fs::copy`
/// is enough for it. The caller sets the mode and the error context exactly as before.
fn copy_file(source: &Path, target: &Path) -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        if is_executable(source) {
            return copy_executable_outside_process(source, target);
        }
    }
    std::fs::copy(source, target)?;
    Ok(())
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;

    std::fs::metadata(path).is_ok_and(|metadata| metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(unix)]
fn copy_executable_outside_process(source: &Path, target: &Path) -> anyhow::Result<()> {
    copy_executable_with(Path::new("/bin/cp"), source, target)
}

/// Copies an executable with `cp`, started through the shared bounded child-process runner.
///
/// `bounded_process::run_with_timeout` applies the child environment allowlist, which replaces the
/// `env_clear` below (the allowlist clears the environment and re-adds only the variables a child
/// may see), and its own session; the TUI status shows the command while it runs. Only a `cp` that
/// cannot be started because it is not there (`NotFound`) falls back to `fs::copy`; every other
/// failure (a non-zero status, a timeout, or a start error that is not `NotFound`) is an error.
///
/// `cp` treats an existing destination directory as "copy inside it"; `fs::copy` fails instead, so
/// the directory is refused here before `cp` runs.
#[cfg(unix)]
fn copy_executable_with(cp: &Path, source: &Path, target: &Path) -> anyhow::Result<()> {
    copy_executable_with_timeout(cp, source, target, COPY_TIMEOUT)
}

#[cfg(unix)]
fn copy_executable_with_timeout(
    cp: &Path,
    source: &Path,
    target: &Path,
    timeout: std::time::Duration,
) -> anyhow::Result<()> {
    if target.is_dir() {
        bail!(
            "cannot copy {} to {}: the destination is a directory",
            source.display(),
            target.display()
        );
    }
    let mut command = std::process::Command::new(cp);
    command
        .arg("--")
        .arg(source)
        .arg(target)
        .env_clear()
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    let outcome = match crate::bounded_process::run_with_timeout(&mut command, timeout) {
        Ok(outcome) => outcome,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::fs::copy(source, target)?;
            return Ok(());
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("start {} for {}", cp.display(), source.display()));
        }
    };
    if outcome.kind != crate::bounded_process::BoundedProcessOutcomeKind::Exited {
        bail!(
            "{} did not finish ({:?}): {}",
            cp.display(),
            outcome.kind,
            String::from_utf8_lossy(&outcome.stderr).trim()
        );
    }
    if !outcome.success() {
        let status = outcome
            .status
            .map_or_else(|| "no status".to_string(), |status| status.to_string());
        bail!(
            "{} exited with {status}: {}",
            cp.display(),
            String::from_utf8_lossy(&outcome.stderr).trim()
        );
    }
    Ok(())
}

fn refusal_error(root: &Path, context: String) -> anyhow::Error {
    let reason = crate::tools::host_write::last_refusal_reason(root)
        .unwrap_or_else(|| "host write refused by --allow policy".to_string());
    anyhow::anyhow!("{reason}: {context}")
}

fn sync_source_tree(
    destination_root: &Path,
    source_root: &Path,
) -> anyhow::Result<RecoveryRestoreReport> {
    let source_files = files_by_relative_path(source_root)?;
    let current_files = files_by_relative_path(destination_root)?;
    let refused_policy = crate::tools::host_write::host_writes_refused();
    if refused_policy {
        let mut first_context = None;
        for (relative, current) in &current_files {
            if source_files.contains_key(relative) {
                continue;
            }
            if !crate::tools::host_write::permit_unless(
                destination_root,
                current,
                crate::tools::host_write::Operation::Remove,
                "recovery_sync",
                false,
            ) {
                first_context.get_or_insert_with(|| {
                    format!("remove rejected Recovery artifact {}", relative.display())
                });
            }
        }
        for (relative, source) in &source_files {
            let target = destination_root.join(relative);
            let copy_satisfied = std::fs::read(source)
                .ok()
                .zip(std::fs::read(&target).ok())
                .is_some_and(|(source_bytes, target_bytes)| source_bytes == target_bytes)
                && std::fs::symlink_metadata(source)
                    .ok()
                    .zip(std::fs::symlink_metadata(&target).ok())
                    .is_some_and(|(source_meta, target_meta)| {
                        source_meta.permissions() == target_meta.permissions()
                    });
            if !crate::tools::host_write::permit_unless(
                destination_root,
                &target,
                crate::tools::host_write::Operation::Copy,
                "recovery_sync",
                copy_satisfied,
            ) {
                first_context.get_or_insert_with(|| {
                    format!("restore Recovery control artifact {}", relative.display())
                });
            }
            if let Ok(metadata) = std::fs::metadata(source) {
                let chmod_satisfied = std::fs::symlink_metadata(&target)
                    .is_ok_and(|target| target.permissions() == metadata.permissions());
                if !crate::tools::host_write::permit_unless(
                    destination_root,
                    &target,
                    crate::tools::host_write::Operation::Chmod,
                    "recovery_sync",
                    chmod_satisfied,
                ) {
                    first_context.get_or_insert_with(|| {
                        format!("restore Recovery control artifact {}", relative.display())
                    });
                }
            }
        }
        if let Some(context) = first_context {
            return Err(refusal_error(destination_root, context));
        }
    }
    let mut removed_file_count = 0usize;
    if !refused_policy {
        for (relative, current) in &current_files {
            if source_files.contains_key(relative) {
                continue;
            }
            let removed =
                crate::tools::host_write::remove_file(destination_root, current, "recovery_sync")
                    .with_context(|| {
                    format!("remove rejected Recovery artifact {}", relative.display())
                })?;
            if !removed {
                return Err(refusal_error(
                    destination_root,
                    format!("remove rejected Recovery artifact {}", relative.display()),
                ));
            }
            removed_file_count += 1;
        }
        for (relative, source) in &source_files {
            let target = destination_root.join(relative);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            #[cfg(test)]
            if test_hooks::should_fail_sync_copy(destination_root) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("simulated failure copying {}", relative.display()),
                ))
                .with_context(|| {
                    format!("restore Recovery control artifact {}", relative.display())
                });
            }
            copy_file(source, &target).with_context(|| {
                format!("restore Recovery control artifact {}", relative.display())
            })?;
            if let Ok(metadata) = std::fs::metadata(source) {
                let _ = std::fs::set_permissions(&target, metadata.permissions());
            }
        }
    }
    let restored_files = files_by_relative_path(destination_root)?;
    let restored_paths = restored_files.values().cloned().collect::<Vec<_>>();
    let restored_sha256 = content_sha256(destination_root, &restored_paths)?;
    let source_paths = source_files.values().cloned().collect::<Vec<_>>();
    let source_sha256 = content_sha256(source_root, &source_paths)?;
    if restored_sha256 != source_sha256 {
        bail!("Recovery source synchronization hash mismatch");
    }
    Ok(RecoveryRestoreReport {
        restored_file_count: source_files.len(),
        removed_file_count,
        snapshot_sha256: restored_sha256,
    })
}

fn copy_source_tree(source_root: &Path, destination_root: &Path) -> anyhow::Result<()> {
    for (relative, source) in files_by_relative_path(source_root)? {
        let destination = destination_root.join(&relative);
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent)?;
        }
        copy_file(&source, &destination)
            .with_context(|| format!("copy Recovery treatment artifact {}", relative.display()))?;
        if let Ok(metadata) = std::fs::metadata(source) {
            let _ = std::fs::set_permissions(&destination, metadata.permissions());
        }
    }
    Ok(())
}

#[cfg(unix)]
fn symlink_directory(source: &Path, destination: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(source, destination)
}

#[cfg(windows)]
fn symlink_directory(source: &Path, destination: &Path) -> std::io::Result<()> {
    std::os::windows::fs::symlink_dir(source, destination)
}

fn files_by_relative_path(root: &Path) -> anyhow::Result<BTreeMap<PathBuf, PathBuf>> {
    let mut paths = Vec::new();
    collect_files(root, root, &mut paths)?;
    paths
        .into_iter()
        .map(|path| {
            let relative = path
                .strip_prefix(root)
                .context("Recovery transaction file escaped workspace")?
                .to_path_buf();
            Ok((relative, path))
        })
        .collect()
}

fn capture(root: &Path, recovery_attempt: u8) -> anyhow::Result<RecoveryBoundarySnapshot> {
    let root = root
        .canonicalize()
        .context("Recovery boundary workspace root is unavailable")?;
    let relative = PathBuf::from(format!(
        ".commandagent/recovery-boundaries/attempt-{recovery_attempt}/workspace"
    ));
    let destination = root.join(&relative);
    if destination.exists() {
        bail!("Recovery boundary snapshot destination already exists");
    }
    let mut files = Vec::new();
    collect_files(&root, &root, &mut files)?;
    let mut total_bytes = 0u64;
    for source in &files {
        let rel = source
            .strip_prefix(&root)
            .context("Recovery boundary source escaped workspace")?;
        let target = destination.join(rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let bytes = std::fs::copy(source, &target)
            .with_context(|| format!("copy Recovery boundary artifact {}", rel.display()))?;
        if let Ok(metadata) = std::fs::metadata(source) {
            let _ = std::fs::set_permissions(&target, metadata.permissions());
        }
        total_bytes = total_bytes.saturating_add(bytes);
    }
    Ok(RecoveryBoundarySnapshot {
        workspace_relative_path: relative.to_string_lossy().replace('\\', "/"),
        file_count: files.len(),
        total_bytes,
        snapshot_sha256: content_sha256(&root, &files)?,
    })
}

fn content_sha256(root: &Path, files: &[PathBuf]) -> anyhow::Result<String> {
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    for path in files {
        let relative = path
            .strip_prefix(root)
            .context("Recovery boundary hash source escaped workspace")?
            .to_string_lossy()
            .replace('\\', "/");
        let metadata = path.metadata()?;
        digest.update(relative.as_bytes());
        digest.update([0]);
        digest.update(metadata.len().to_be_bytes());
        let mut file = std::fs::File::open(path)?;
        loop {
            let read = file.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            digest.update(&buffer[..read]);
        }
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn collect_files(root: &Path, directory: &Path, files: &mut Vec<PathBuf>) -> anyhow::Result<()> {
    let mut entries = std::fs::read_dir(directory)
        .with_context(|| format!("read Recovery boundary directory {}", directory.display()))?
        .collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        let rel = path
            .strip_prefix(root)
            .context("Recovery boundary entry escaped workspace")?;
        if excluded(rel) {
            continue;
        }
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            // This existing runtime tool link is installed by
            // prepare_runtime_workspace, like the excluded node_modules link.
            if rel == Path::new(".goal-verify-tools") {
                continue;
            }
            bail!("Recovery boundary refuses symlink: {}", rel.display());
        } else if file_type.is_dir() {
            collect_files(root, &path, files)?;
        } else if file_type.is_file() {
            files.push(path);
        }
    }
    Ok(())
}

fn excluded(relative: &Path) -> bool {
    let mut components = relative
        .components()
        .filter_map(|part| part.as_os_str().to_str());
    if components
        .clone()
        .any(|part| EXCLUDED_DIRECTORIES.contains(&part))
    {
        return true;
    }
    let Some(name) = components.next_back() else {
        return true;
    };
    SENSITIVE_NAMES.contains(&name)
        || name.starts_with(".env.")
        || matches!(
            Path::new(name)
                .extension()
                .and_then(|extension| extension.to_str()),
            Some("pyc" | "pyo" | "gcda" | "gcno" | "profraw")
        )
}

const RECOVERY_CARRY_EVIDENCE: &str = ".commandagent/recovery-runtime/cli-case-binding-carry.json";

#[cfg(test)]
fn recovery_run_key(root: &Path) -> Option<String> {
    let mut candidates = Vec::new();
    collect_event_files(root, 0, &mut candidates);
    candidates.sort_by(|left, right| {
        let left_modified = left
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok();
        let right_modified = right
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok();
        left_modified
            .cmp(&right_modified)
            .then_with(|| left.cmp(right))
    });
    let events = candidates.pop()?;
    crate::planner::profiles::python_cli::runtime::run_key_for_events_file(&events)
}

#[cfg(test)]
fn collect_event_files(directory: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 5 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            if matches!(
                name.as_ref(),
                ".git"
                    | ".venv"
                    | "venv"
                    | "node_modules"
                    | "target"
                    | "__pycache__"
                    | "recovery-boundaries"
                    | "recovery-treatments"
                    | "recovery-observations"
            ) {
                continue;
            }
            collect_event_files(&path, depth + 1, out);
        } else if file_type.is_file() && name == "events.jsonl" {
            out.push(path);
        }
    }
}

fn carry_cli_case_binding(
    source_root: &Path,
    treatment: &Path,
    run_key: Option<&str>,
) -> anyhow::Result<()> {
    if source_root.join("cli/main.py").is_file() {
        // The legacy cli/main.py layout keeps its existing recovery behavior.
        return Ok(());
    }
    const RELATIVE: &str = ".commandagent/evidence/cli-case-binding.json";
    let source = source_root.join(RELATIVE);
    let target = treatment.join(RELATIVE);
    let mut outcome = "missing";
    let mut detail: Option<String> = None;
    let mut bytes_to_carry: Option<Vec<u8>> = None;
    match std::fs::read(&source) {
        Ok(bytes) => match serde_json::from_slice::<
            crate::planner::profiles::python_cli::argv_probe::CaseBinding,
        >(&bytes)
        {
            Ok(binding) => match run_key {
                None => outcome = "no_run_key",
                Some(key) if binding.run_key.as_deref() != Some(key) => {
                    outcome = "run_key_mismatch";
                    detail = Some(format!("record run_key does not match current run {key}"));
                }
                Some(_) => {
                    outcome = "carried";
                    bytes_to_carry = Some(bytes);
                }
            },
            Err(error) => {
                outcome = "unreadable";
                detail = Some(error.to_string());
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            outcome = "unreadable";
            detail = Some(error.to_string());
        }
    }
    if let Some(bytes) = bytes_to_carry {
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&target, bytes)?;
    } else if target.exists() {
        let _ = std::fs::remove_file(&target);
    }
    let record_path = treatment.join(RECOVERY_CARRY_EVIDENCE);
    if let Some(parent) = record_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let record = serde_json::json!({
        "relative": RELATIVE,
        "outcome": outcome,
        "detail": detail,
        "run_key": run_key,
        "source": source.to_string_lossy(),
        "carried": outcome == "carried",
    });
    std::fs::write(
        record_path,
        format!("{}\n", serde_json::to_string_pretty(&record)?),
    )?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod test_hooks {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    thread_local! {
        static FAIL_SYNC_COPY_WORKSPACE: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    #[must_use]
    pub(crate) struct FailSyncCopyGuard {
        _private: (),
    }

    impl Drop for FailSyncCopyGuard {
        fn drop(&mut self) {
            FAIL_SYNC_COPY_WORKSPACE.with(|cell| {
                cell.borrow_mut().take();
            });
        }
    }

    /// Arms a thread-local fault injection hook that causes `sync_source_tree`
    /// to fail when copying an artifact into the specified workspace root.
    ///
    /// The hook consumes itself upon the first injected failure so that any
    /// subsequent control retention / transaction rollback can succeed, and
    /// resets automatically when the returned guard is dropped.
    pub(crate) fn fail_sync_source_tree_copy_for_workspace(
        workspace_root: &Path,
    ) -> FailSyncCopyGuard {
        let canonical = workspace_root
            .canonicalize()
            .unwrap_or_else(|_| workspace_root.to_path_buf());
        FAIL_SYNC_COPY_WORKSPACE.with(|cell| {
            *cell.borrow_mut() = Some(canonical);
        });
        FailSyncCopyGuard { _private: () }
    }

    pub(crate) fn should_fail_sync_copy(destination_root: &Path) -> bool {
        let canonical = destination_root
            .canonicalize()
            .unwrap_or_else(|_| destination_root.to_path_buf());
        FAIL_SYNC_COPY_WORKSPACE.with(|cell| {
            let mut borrow = cell.borrow_mut();
            if borrow.as_ref() == Some(&canonical) {
                borrow.take();
                return true;
            }
            false
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn promotion_guard_fixture(
        mutate: impl FnOnce(&mut serde_json::Value),
    ) -> (tempfile::TempDir, PathBuf, PathBuf, String) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let treatment = root.join(".commandagent/recovery-treatments/attempt-1/workspace");
        std::fs::create_dir_all(treatment.join("src/app")).unwrap();
        std::fs::write(treatment.join("src/app/main.py"), "print('app:hello')\n").unwrap();
        std::fs::write(
            treatment.join("pyproject.toml"),
            "[project]\nname = \"app\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        std::fs::write(treatment.join("README.md"), "# app\n").unwrap();
        let events = root.join(".commandagent/events.jsonl");
        std::fs::create_dir_all(events.parent().unwrap()).unwrap();
        std::fs::write(
            &events,
            "{\"event\":\"run_start\"}\n{\"event\":\"ultra_final_acceptance\",\"profile_behavior_probe_status\":\"pass\"}\n",
        )
        .unwrap();
        let key = crate::planner::profiles::python_cli::runtime::run_key_for_events_file(&events)
            .unwrap();
        let hash = crate::planner::profiles::python_cli::runtime::program_readme_sha256(&treatment)
            .unwrap();
        let mut summary = serde_json::json!({
            "status": "full",
            "assurance": "full",
            "evidence": {
                "probe_attempted": true,
                "binding_intact": true,
                "checks": {
                    "cli_probe": "pass",
                    "help_binding": "pass",
                    "cli_output_claims": "pass",
                    "cli_rerun_consistency": "pass"
                }
            },
            "reasons": [],
            "run_key": key,
            "content_sha256": hash,
        });
        mutate(&mut summary);
        let treatment_evidence = treatment.join(".commandagent/evidence");
        std::fs::create_dir_all(&treatment_evidence).unwrap();
        std::fs::write(
            treatment_evidence.join("cli-assurance.json"),
            serde_json::to_vec_pretty(&summary).unwrap(),
        )
        .unwrap();
        let main_evidence = root.join(".commandagent/evidence");
        std::fs::create_dir_all(&main_evidence).unwrap();
        for name in ["cli-assurance.json", "cli-probe.json"] {
            std::fs::write(main_evidence.join(name), b"old evidence").unwrap();
        }
        (dir, treatment, events, key)
    }

    #[test]
    fn promotion_guard_rejects_mismatched_content_hash() {
        let (dir, treatment, events, key) = promotion_guard_fixture(|summary| {
            summary["content_sha256"] = serde_json::json!("0".repeat(64));
        });
        assert!(!python_cli_evidence_promotable(
            &treatment,
            &key,
            Some(&events)
        ));
        promote_treatment_for_profile(dir.path(), &treatment, Some(&events), "python-cli").unwrap();
        for name in ["cli-assurance.json", "cli-probe.json"] {
            assert!(
                !dir.path()
                    .join(".commandagent/evidence")
                    .join(name)
                    .exists(),
                "{name}"
            );
        }
    }

    #[test]
    fn promotion_guard_rejects_mismatched_run_key() {
        let (_dir, treatment, events, key) = promotion_guard_fixture(|summary| {
            summary["run_key"] = serde_json::json!("other-run-key");
        });
        assert!(!python_cli_evidence_promotable(
            &treatment,
            &key,
            Some(&events)
        ));
    }

    #[test]
    fn promotion_removes_old_evidence_when_unconfirmed() {
        let (dir, treatment, events, key) = promotion_guard_fixture(|summary| {
            summary["content_sha256"] = serde_json::json!("wrong-content");
        });
        assert!(!python_cli_evidence_promotable(
            &treatment,
            &key,
            Some(&events)
        ));
        promote_treatment_for_profile(dir.path(), &treatment, Some(&events), "python-cli").unwrap();
        for name in ["cli-assurance.json", "cli-probe.json"] {
            assert!(
                !dir.path()
                    .join(".commandagent/evidence")
                    .join(name)
                    .exists(),
                "old evidence was not removed: {name}"
            );
        }
    }

    #[test]
    fn captures_source_and_excludes_runtime_cache_and_secrets() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::create_dir_all(dir.path().join(".next/cache")).unwrap();
        std::fs::create_dir_all(dir.path().join("node_modules/pkg")).unwrap();
        std::fs::write(dir.path().join("src/app.py"), "print('ok')\n").unwrap();
        std::fs::write(dir.path().join(".next/cache/large.bin"), vec![0; 4096]).unwrap();
        std::fs::write(dir.path().join("node_modules/pkg/index.js"), "cache\n").unwrap();
        std::fs::write(dir.path().join(".env"), "SECRET=value\n").unwrap();

        let captured = capture(dir.path(), 1).unwrap();
        let snapshot = dir.path().join(&captured.workspace_relative_path);

        assert_eq!(captured.file_count, 1);
        assert_eq!(captured.snapshot_sha256.len(), 64);
        assert!(snapshot.join("src/app.py").is_file());
        assert!(!snapshot.join(".next").exists());
        assert!(!snapshot.join("node_modules").exists());
        assert!(!snapshot.join(".env").exists());
    }

    #[test]
    fn existing_attempt_snapshot_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("app.py"), "pass\n").unwrap();
        capture(dir.path(), 1).unwrap();
        let error = capture(dir.path(), 1).unwrap_err();
        assert!(error.to_string().contains("already exists"), "{error:#}");
    }

    #[test]
    fn python_cli_promotion_keeps_user_evidence_help_binding_byte_for_byte() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = b"user help-binding bytes\n";
        std::fs::create_dir_all(dir.path().join("evidence")).unwrap();
        std::fs::write(dir.path().join("evidence/help-binding.json"), bytes).unwrap();
        let treatment = dir
            .path()
            .join(".commandagent/recovery-treatments/attempt-1/workspace");
        std::fs::create_dir_all(treatment.join("evidence")).unwrap();
        std::fs::write(treatment.join("evidence/help-binding.json"), bytes).unwrap();

        promote_treatment_for_profile(dir.path(), &treatment, None, "python-cli").unwrap();

        assert_eq!(
            std::fs::read(dir.path().join("evidence/help-binding.json")).unwrap(),
            bytes
        );
    }

    #[test]
    fn non_python_cli_promotion_leaves_user_evidence_folder_byte_for_byte_unchanged() {
        for profile in [
            "generic",
            "nextjs",
            "acme-nextjs",
            "static-site",
            "cap-standalone",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let files = [
                (
                    "evidence/help-binding.json",
                    b"user help-binding bytes\n".as_slice(),
                ),
                (
                    "evidence/cli-assurance.json",
                    b"user assurance bytes\n".as_slice(),
                ),
                ("evidence/notes.txt", b"user notes\n".as_slice()),
            ];
            for (relative, bytes) in files {
                let path = dir.path().join(relative);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, bytes).unwrap();
            }
            let treatment = dir
                .path()
                .join(".commandagent/recovery-treatments/attempt-1/workspace");
            for (relative, bytes) in files {
                let path = treatment.join(relative);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, bytes).unwrap();
            }

            promote_treatment_for_profile(dir.path(), &treatment, None, profile).unwrap();

            for (relative, bytes) in files {
                assert_eq!(
                    std::fs::read(dir.path().join(relative)).unwrap(),
                    bytes,
                    "{profile}: {relative}"
                );
            }
        }
    }

    #[test]
    fn rejected_treatment_restores_control_and_preserves_runtime_evidence() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("app.py"), "print('fixed')\n").unwrap();
        let captured = capture_for_transaction(dir.path(), 1).unwrap();
        std::fs::write(dir.path().join("app.py"), "raise KeyError('regression')\n").unwrap();
        std::fs::write(dir.path().join("invented.txt"), "recovery output\n").unwrap();
        std::fs::create_dir_all(dir.path().join(".anvil")).unwrap();
        std::fs::write(dir.path().join(".anvil/events.jsonl"), "evidence\n").unwrap();

        let report = restore_transaction(dir.path(), &captured).unwrap();

        assert_eq!(
            std::fs::read_to_string(dir.path().join("app.py")).unwrap(),
            "print('fixed')\n"
        );
        assert!(!dir.path().join("invented.txt").exists());
        assert_eq!(
            std::fs::read_to_string(dir.path().join(".anvil/events.jsonl")).unwrap(),
            "evidence\n"
        );
        assert_eq!(report.restored_file_count, 1);
        assert_eq!(report.removed_file_count, 1);
        assert_eq!(report.snapshot_sha256, captured.snapshot_sha256);
    }

    #[test]
    fn read_only_refuses_restore_and_promotion_without_partial_mutation() {
        use crate::tools::allow_policy::{AllowTarget, install};
        use crate::tools::host_write::{TestEventsGuard, reset_for_tests};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let events = root.join(".commandagent/test-events.jsonl");
        let _events = TestEventsGuard::enter(&events);
        reset_for_tests();
        let _policy = install(false, &[AllowTarget::Read]);
        std::fs::write(root.join("app.py"), "print('fixed')\n").unwrap();
        let captured = capture_for_transaction(&root, 1).unwrap();
        std::fs::write(root.join("app.py"), "raise KeyError('regression')\n").unwrap();

        let error = restore_transaction(&root, &captured).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("host write refused by --allow read"),
            "{error:#}"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("app.py")).unwrap(),
            "raise KeyError('regression')\n"
        );
        let events = std::fs::read_to_string(&events).unwrap_or_default();
        assert!(
            events.contains(r#""event":"host_write_suppressed""#),
            "{events}"
        );
        assert!(events.contains(r#""path":"app.py""#), "{events}");

        let dir2 = tempfile::tempdir().unwrap();
        let root2 = dir2.path().canonicalize().unwrap();
        std::fs::write(root2.join("app.py"), "print('fixed')\n").unwrap();
        let captured2 = capture_for_transaction(&root2, 2).unwrap();
        std::fs::write(root2.join("invented.txt"), "extra\n").unwrap();
        let error = restore_transaction(&root2, &captured2).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("host write refused by --allow read"),
            "{error:#}"
        );
        assert_eq!(
            std::fs::read_to_string(root2.join("invented.txt")).unwrap(),
            "extra\n"
        );
    }

    #[test]
    fn read_only_refuses_restore_in_a_recovery_treatment_workspace() {
        use crate::tools::allow_policy::{AllowTarget, install};
        use crate::tools::host_write::{TestEventsGuard, reset_for_tests};

        let dir = tempfile::tempdir().unwrap();
        let outer = dir.path().canonicalize().unwrap();
        let root = outer.join(".commandagent/recovery-treatments/attempt-1/workspace");
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let events = root.join(".commandagent/test-events.jsonl");
        let _events = TestEventsGuard::enter(&events);
        reset_for_tests();
        let _policy = install(false, &[AllowTarget::Read]);
        std::fs::write(root.join("app.py"), "print('fixed')\n").unwrap();
        let captured = capture_for_transaction(&root, 1).unwrap();
        std::fs::write(root.join("app.py"), "print('broken')\n").unwrap();

        let error = restore_transaction(&root, &captured).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("host write refused by --allow read"),
            "{error:#}"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("app.py")).unwrap(),
            "print('broken')\n"
        );
        // Its own record namespace remains writable even inside a treatment workspace.
        assert!(
            crate::tools::host_write::write_file(
                &root,
                &root.join(".commandagent/evidence/a.json"),
                b"{}\n",
                "test",
            )
            .unwrap()
        );
    }

    #[test]
    fn read_only_refused_source_copy_moves_no_evidence_record() {
        use crate::tools::allow_policy::{AllowTarget, install};
        use crate::tools::host_write::{TestEventsGuard, reset_for_tests};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let events = root.join(".commandagent/test-events.jsonl");
        let _events = TestEventsGuard::enter(&events);
        reset_for_tests();
        let _policy = install(false, &[AllowTarget::Read]);
        std::fs::create_dir_all(root.join(".commandagent/evidence")).unwrap();
        std::fs::write(
            root.join(".commandagent/evidence/cli-assurance.json"),
            b"main-old",
        )
        .unwrap();
        std::fs::create_dir_all(root.join("evidence")).unwrap();
        std::fs::write(root.join("evidence/cli-assurance.json"), b"legacy-old").unwrap();
        let treatment = root.join(".commandagent/recovery-treatments/attempt-1/workspace");
        std::fs::create_dir_all(treatment.join(".commandagent/evidence")).unwrap();
        std::fs::write(
            treatment.join(".commandagent/evidence/cli-assurance.json"),
            b"treatment-new",
        )
        .unwrap();
        std::fs::write(treatment.join("README.md"), b"treatment README\n").unwrap();

        let error =
            promote_treatment_for_profile(&root, &treatment, None, "python-cli").unwrap_err();

        assert!(
            error
                .to_string()
                .contains("host write refused by --allow read"),
            "{error:#}"
        );
        assert_eq!(
            std::fs::read(root.join(".commandagent/evidence/cli-assurance.json")).unwrap(),
            b"main-old"
        );
        assert_eq!(
            std::fs::read(root.join("evidence/cli-assurance.json")).unwrap(),
            b"legacy-old"
        );
    }

    #[test]
    fn read_only_promotion_refuses_to_remove_old_evidence_without_source_changes() {
        use crate::tools::allow_policy::{AllowTarget, install};
        use crate::tools::host_write::{TestEventsGuard, reset_for_tests};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let events = root.join(".commandagent/test-events.jsonl");
        let _events = TestEventsGuard::enter(&events);
        reset_for_tests();
        let _policy = install(false, &[AllowTarget::Read]);
        std::fs::write(root.join("app.py"), "print('same')\n").unwrap();
        std::fs::create_dir_all(root.join("evidence")).unwrap();
        std::fs::write(root.join("evidence/cli-assurance.json"), b"old-evidence\n").unwrap();
        let treatment = root.join(".commandagent/recovery-treatments/attempt-1/workspace");
        std::fs::create_dir_all(treatment.join("evidence")).unwrap();
        std::fs::write(treatment.join("app.py"), "print('same')\n").unwrap();
        std::fs::write(
            treatment.join("evidence/cli-assurance.json"),
            b"old-evidence\n",
        )
        .unwrap();

        let _report = promote_treatment_for_profile(&root, &treatment, None, "python-cli").unwrap();

        assert_eq!(
            std::fs::read(root.join("evidence/cli-assurance.json")).unwrap(),
            b"old-evidence\n"
        );
        let events_text = std::fs::read_to_string(&events).unwrap_or_default();
        assert!(
            events_text.contains(r#""event":"host_write_suppressed""#),
            "{events_text}"
        );
        assert!(
            events_text.contains(r#""path":"evidence/cli-assurance.json""#),
            "{events_text}"
        );
        assert!(
            events_text.contains(r#""operation":"remove""#),
            "{events_text}"
        );
        assert!(
            events_text.contains(r#""trigger":"recovery_evidence""#),
            "{events_text}"
        );
        assert!(
            events_text.contains(r#""allow_scope":"read""#),
            "{events_text}"
        );
    }

    #[test]
    fn isolated_treatment_changes_only_after_promotion() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("app.py"), "print('control')\n").unwrap();
        std::fs::create_dir_all(dir.path().join("node_modules/pkg")).unwrap();
        std::fs::write(dir.path().join("node_modules/pkg/index.js"), "runtime\n").unwrap();
        let captured = capture_for_transaction(dir.path(), 1).unwrap();
        let treatment = prepare_treatment(dir.path(), &captured, 1).unwrap();

        assert!(treatment.join("node_modules").is_symlink());
        std::fs::write(treatment.join("app.py"), "print('treatment')\n").unwrap();
        std::fs::write(treatment.join("added.py"), "pass\n").unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("app.py")).unwrap(),
            "print('control')\n"
        );

        let report = promote_treatment(dir.path(), &treatment).unwrap();

        assert_eq!(
            std::fs::read_to_string(dir.path().join("app.py")).unwrap(),
            "print('treatment')\n"
        );
        assert!(dir.path().join("added.py").is_file());
        assert_eq!(report.restored_file_count, 2);
        let boundary = dir.path().join(&captured.workspace_relative_path);
        assert_eq!(
            std::fs::read_to_string(boundary.join("app.py")).unwrap(),
            "print('control')\n"
        );
    }

    #[test]
    fn treatment_delta_separates_attempted_product_and_runtime_evidence_changes() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("app.py"), "print('control')\n").unwrap();
        std::fs::write(dir.path().join("removed.py"), "pass\n").unwrap();
        std::fs::create_dir_all(dir.path().join("evidence")).unwrap();
        std::fs::write(dir.path().join("evidence/before.json"), "{}\n").unwrap();
        let captured = capture_for_transaction(dir.path(), 1).unwrap();
        let treatment = prepare_treatment(dir.path(), &captured, 1).unwrap();
        std::fs::write(treatment.join("app.py"), "print('treatment')\n").unwrap();
        std::fs::remove_file(treatment.join("removed.py")).unwrap();
        std::fs::write(treatment.join("added.py"), "pass\n").unwrap();
        std::fs::write(treatment.join("evidence/before.json"), "{\"ok\":true}\n").unwrap();
        std::fs::write(treatment.join("evidence/after.json"), "{}\n").unwrap();

        let delta = treatment_delta(dir.path(), &captured, &treatment).unwrap();

        assert_eq!(delta.product.changed_paths, ["app.py"]);
        assert_eq!(delta.product.added_paths, ["added.py"]);
        assert_eq!(delta.product.removed_paths, ["removed.py"]);
        assert_eq!(
            delta.runtime_evidence.changed_paths,
            ["evidence/before.json"]
        );
        assert_eq!(delta.runtime_evidence.added_paths, ["evidence/after.json"]);
        assert!(delta.runtime_evidence.removed_paths.is_empty());
    }

    #[test]
    fn isolated_preflight_allows_registered_outputs_but_detects_source_mutation() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("app.py"), "print('control')\n").unwrap();
        std::fs::create_dir_all(dir.path().join("output")).unwrap();
        std::fs::write(dir.path().join("output/results.json"), "{\"value\":1}\n").unwrap();
        let captured = capture_for_transaction(dir.path(), 1).unwrap();
        let observation = prepare_preflight_observation(dir.path(), &captured, 1).unwrap();
        let allowed = ["output/results.json".to_string()];
        let before = current_preflight_source_sha256(&observation, &allowed).unwrap();

        std::fs::create_dir_all(observation.join("evidence")).unwrap();
        std::fs::write(observation.join("evidence/check.json"), "{}\n").unwrap();
        assert_eq!(
            current_preflight_source_sha256(&observation, &allowed).unwrap(),
            before
        );

        std::fs::write(observation.join("output/results.json"), "{\"value\":2}\n").unwrap();
        assert_eq!(
            current_preflight_source_sha256(&observation, &allowed).unwrap(),
            before
        );

        std::fs::write(observation.join("app.py"), "print('changed')\n").unwrap();
        assert_ne!(
            current_preflight_source_sha256(&observation, &allowed).unwrap(),
            before
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("app.py")).unwrap(),
            "print('control')\n"
        );
    }

    /// Makes a fixture executable without opening it for writing in this process, the shape
    /// `tests/support/exec_fixture.rs::stage` uses (Issue #1045).
    #[cfg(unix)]
    fn make_executable(path: &Path) {
        let output = std::process::Command::new("/bin/chmod")
            .arg("755")
            .arg(path)
            .env_clear()
            .output()
            .unwrap_or_else(|error| panic!("chmod {}: {error}", path.display()));
        assert!(
            output.status.success(),
            "chmod {} failed: {}; stderr: {}",
            path.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim_end()
        );
    }

    #[cfg(unix)]
    fn write_executable(path: &Path, body: &str) {
        use std::io::Write as _;

        let mut child = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg("cat > \"$TARGET\" && chmod -- 755 \"$TARGET\"")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("TARGET", path)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap_or_else(|error| panic!("write executable {}: {error}", path.display()));
        let written = child
            .stdin
            .take()
            .expect("write_executable pipes stdin")
            .write_all(body.as_bytes());
        if let Err(error) = written
            && error.kind() != std::io::ErrorKind::BrokenPipe
        {
            // The pipe is closed (the handle above was dropped); stop and reap
            // the child before panicking, so no running or zombie child remains.
            let _ = child.kill();
            let _ = child.wait();
            panic!("write executable {}: {error}", path.display());
        }
        let output = child.wait_with_output().unwrap_or_else(|error| {
            panic!("write executable {}: cannot wait: {error}", path.display())
        });
        assert!(
            output.status.success(),
            "write executable {} with mode 755 failed: {}; stderr: {}",
            path.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim_end()
        );
    }

    /// The targets this process holds open for writing, read from its own descriptor table.
    /// A copy made here appears; a copy made by a child of its own does not.
    #[cfg(target_os = "linux")]
    fn writing_descriptor_targets() -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir("/proc/self/fd") else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|entry| {
                let fd = entry.file_name().to_str()?.parse::<i32>().ok()?;
                // SAFETY: F_GETFL reads a flag from a descriptor number and takes no pointer.
                let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
                if flags == -1 || (flags & libc::O_ACCMODE) == libc::O_RDONLY {
                    return None;
                }
                std::fs::read_link(entry.path()).ok()
            })
            .collect()
    }

    #[cfg(target_os = "macos")]
    fn writing_descriptor_targets() -> Vec<PathBuf> {
        use std::os::unix::ffi::OsStrExt as _;

        let Ok(entries) = std::fs::read_dir("/dev/fd") else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|entry| {
                let fd = entry.file_name().to_str()?.parse::<i32>().ok()?;
                // SAFETY: F_GETFL reads a flag from a descriptor number and takes no pointer.
                let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
                if flags == -1 || (flags & libc::O_ACCMODE) == libc::O_RDONLY {
                    return None;
                }
                let mut path = [0i8; libc::PATH_MAX as usize];
                // SAFETY: F_GETPATH writes at most PATH_MAX bytes, and `path` is that long.
                if unsafe { libc::fcntl(fd, libc::F_GETPATH, path.as_mut_ptr()) } == -1 {
                    return None;
                }
                // SAFETY: the kernel wrote a NUL-terminated path into the buffer.
                let path = unsafe { std::ffi::CStr::from_ptr(path.as_ptr()) };
                Some(PathBuf::from(std::ffi::OsStr::from_bytes(path.to_bytes())))
            })
            .collect()
    }

    /// The treatment and observation workspaces (`copy_source_tree`) and the promoted or restored
    /// live workspace (`sync_source_tree`) are roots a later command runs in, so their executables
    /// are exec'd. The copy keeps the bytes and the mode, and the destination really runs.
    #[cfg(unix)]
    #[test]
    fn copied_and_synced_executables_keep_their_mode_and_run() {
        let source = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(source.path().join("scripts")).unwrap();
        let tool = source.path().join("scripts/run.sh");
        write_executable(&tool, "#!/bin/sh\nprintf 'ran\\n'\n");
        let mode = std::fs::metadata(&tool).unwrap().permissions();
        let bytes = std::fs::read(&tool).unwrap();

        let treatment = tempfile::tempdir().unwrap();
        copy_source_tree(source.path(), treatment.path()).unwrap();
        let copied = treatment.path().join("scripts/run.sh");
        assert_eq!(std::fs::read(&copied).unwrap(), bytes);
        assert_eq!(std::fs::metadata(&copied).unwrap().permissions(), mode);
        let ran = std::process::Command::new(&copied).output().unwrap();
        assert!(ran.status.success(), "copied executable: {ran:?}");
        assert_eq!(ran.stdout, b"ran\n");

        let live = tempfile::tempdir().unwrap();
        std::fs::write(live.path().join("stale.txt"), "old\n").unwrap();
        sync_source_tree(live.path(), source.path()).unwrap();
        let restored = live.path().join("scripts/run.sh");
        assert_eq!(std::fs::read(&restored).unwrap(), bytes);
        assert_eq!(std::fs::metadata(&restored).unwrap().permissions(), mode);
        assert!(!live.path().join("stale.txt").exists());
        let ran = std::process::Command::new(&restored).output().unwrap();
        assert!(ran.status.success(), "restored executable: {ran:?}");
        assert_eq!(ran.stdout, b"ran\n");
    }

    /// A host without `/bin/cp` (`NotFound`) falls back to `fs::copy`; the copy keeps its bytes
    /// and mode and still runs.
    #[cfg(unix)]
    #[test]
    fn a_missing_cp_falls_back_to_fs_copy() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("tool.sh");
        write_executable(&source, "#!/bin/sh\nprintf 'fallback\\n'\n");
        let mode = std::fs::metadata(&source).unwrap().permissions();
        let target = dir.path().join("copied.sh");

        copy_executable_with(&dir.path().join("no-such-cp"), &source, &target).unwrap();

        assert_eq!(
            std::fs::read(&target).unwrap(),
            std::fs::read(&source).unwrap()
        );
        assert_eq!(std::fs::metadata(&target).unwrap().permissions(), mode);
        // This fallback is the one copy that runs in this process, so another test
        // thread forked during it can still hold the destination open for writing
        // when it is exec'd. The script runs through `sh` here, which reads it
        // rather than exec'ing it; the bytes and the mode above already hold the
        // copy, and this holds that it still runs.
        let ran = std::process::Command::new("/bin/sh")
            .arg(&target)
            .output()
            .unwrap();
        assert!(ran.status.success(), "fallback copy: {ran:?}");
        assert_eq!(ran.stdout, b"fallback\n");
    }

    /// Only a `cp` that cannot be started (`NotFound`) falls back. A `cp` that starts and fails
    /// (here: the copy's parent directory is missing) is reported, and nothing is written.
    #[cfg(unix)]
    #[test]
    fn a_cp_failure_that_is_not_missing_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("tool.sh");
        write_executable(&source, "#!/bin/sh\nexit 0\n");
        let target = dir.path().join("missing-parent/copied.sh");

        let error = copy_executable_with(Path::new("/bin/cp"), &source, &target).unwrap_err();

        assert!(!target.exists(), "{error:#}");
        assert!(format!("{error:#}").contains("cp"), "{error:#}");
    }

    /// `fs::copy` fails when the destination is an existing directory; `cp` would copy inside
    /// it. The executable copy refuses the directory before `cp` starts, and nothing is written.
    #[cfg(unix)]
    #[test]
    fn a_copy_onto_an_existing_directory_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("tool.sh");
        write_executable(&source, "#!/bin/sh\nexit 0\n");
        let target = dir.path().join("existing");
        std::fs::create_dir(&target).unwrap();

        let error = copy_executable_with(Path::new("/bin/cp"), &source, &target).unwrap_err();

        assert!(format!("{error:#}").contains("directory"), "{error:#}");
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
    }

    /// Only `NotFound` falls back: a `cp` that is there but cannot be started
    /// (`PermissionDenied`) is an error, and the source is not copied here.
    #[cfg(unix)]
    #[test]
    fn a_cp_that_cannot_start_is_reported_and_does_not_fall_back() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("tool.sh");
        write_executable(&source, "#!/bin/sh\nexit 0\n");
        let cp = dir.path().join("not-executable-cp");
        std::fs::write(&cp, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&cp, std::fs::Permissions::from_mode(0o644)).unwrap();
        let target = dir.path().join("copied.sh");

        let error = copy_executable_with(&cp, &source, &target).unwrap_err();

        assert!(!target.exists(), "{error:#}");
        assert!(
            format!("{error:#}").contains("not-executable-cp"),
            "{error:#}"
        );
    }

    /// A `cp` that starts and runs past the bound is reported, and nothing falls back.
    #[cfg(unix)]
    #[test]
    fn a_cp_that_times_out_is_reported_and_does_not_fall_back() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("tool.sh");
        write_executable(&source, "#!/bin/sh\nexit 0\n");
        let cp = dir.path().join("hanging-cp");
        write_executable(&cp, "#!/bin/sh\nsleep 30\n");
        let target = dir.path().join("copied.sh");

        let error = copy_executable_with_timeout(
            &cp,
            &source,
            &target,
            std::time::Duration::from_millis(100),
        )
        .unwrap_err();

        assert!(!target.exists(), "{error:#}");
        assert!(format!("{error:#}").contains("did not finish"), "{error:#}");
    }

    /// `fs::copy` keeps the destination open for writing in this process while it copies, and a
    /// child forked in that window keeps the descriptor until its own exec, so an exec of the copy
    /// then fails with `ETXTBSY`. The executable copy must not appear in this process's descriptor
    /// table at all: the scanner reads the table while the copy runs, and the copy's own process
    /// (a `/bin/cp` child) is not this one.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn an_executable_copy_keeps_no_writing_descriptor_in_this_process() {
        const ROUNDS: usize = 4;
        const FILES: usize = 8;
        const BYTES: usize = 4 << 20;

        let source = tempfile::tempdir().unwrap();
        let mut payload = Vec::with_capacity(BYTES);
        payload.extend_from_slice(b"#!/bin/sh\nexit 0\n");
        payload.resize(BYTES, b'#');
        for index in 0..FILES {
            let path = source.path().join(format!("tool-{index}.sh"));
            std::fs::write(&path, &payload).unwrap();
            make_executable(&path);
        }

        for round in 0..ROUNDS {
            let destination = tempfile::tempdir().unwrap();
            let root = std::fs::canonicalize(destination.path()).unwrap();

            // A destination that already holds the file (the restore/promote case) makes
            // `fs::copy` open it for writing on every platform, not clone it.
            for index in 0..FILES {
                std::fs::write(root.join(format!("tool-{index}.sh")), b"old\n").unwrap();
            }

            // Positive control: the scanner sees a descriptor this test opened for writing.
            let probe_path = root.join("scanner-probe");
            let probe_file = std::fs::File::create(&probe_path).unwrap();
            let probe = std::fs::canonicalize(&probe_path).unwrap();
            assert!(
                writing_descriptor_targets()
                    .iter()
                    .filter_map(|path| std::fs::canonicalize(path).ok())
                    .any(|path| path == probe),
                "the scanner does not see a descriptor this process opened for writing"
            );
            drop(probe_file);
            std::fs::remove_file(&probe_path).unwrap();

            let started = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let ready = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let hit = std::sync::Arc::new(std::sync::Mutex::new(None::<PathBuf>));
            let scanner = {
                let started = std::sync::Arc::clone(&started);
                let ready = std::sync::Arc::clone(&ready);
                let done = std::sync::Arc::clone(&done);
                let hit = std::sync::Arc::clone(&hit);
                let root = root.clone();
                std::thread::spawn(move || {
                    while !started.load(std::sync::atomic::Ordering::Acquire) {
                        std::thread::yield_now();
                    }
                    ready.store(true, std::sync::atomic::Ordering::Release);
                    while !done.load(std::sync::atomic::Ordering::Acquire) {
                        for path in writing_descriptor_targets() {
                            let Ok(path) = std::fs::canonicalize(&path) else {
                                continue;
                            };
                            if path.starts_with(&root)
                                && std::fs::metadata(&path).is_ok_and(|metadata| metadata.is_file())
                            {
                                *hit.lock().unwrap() = Some(path);
                            }
                        }
                        std::thread::yield_now();
                    }
                })
            };
            started.store(true, std::sync::atomic::Ordering::Release);
            while !ready.load(std::sync::atomic::Ordering::Acquire) {
                std::thread::yield_now();
            }
            if round % 2 == 0 {
                copy_source_tree(source.path(), &root).unwrap();
            } else {
                sync_source_tree(&root, source.path()).unwrap();
            }
            done.store(true, std::sync::atomic::Ordering::Release);
            scanner.join().unwrap();
            let hit = hit.lock().unwrap();
            assert!(
                hit.is_none(),
                "round {round}: the executable copy was open for writing in this process: {hit:?}"
            );
        }
    }

    #[test]
    fn snapshot_content_hash_has_a_cross_harness_fixed_vector() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, "x\n").unwrap();
        assert_eq!(
            content_sha256(dir.path(), &[path]).unwrap(),
            "fca205d27f585d85835e310c03faf89448c6707cc889e2fda18085ae527122bf"
        );
    }

    #[test]
    fn test_hooks_fail_sync_copy_is_scoped_and_resets_on_drop() {
        let dir1 = tempfile::tempdir().unwrap();
        let dir2 = tempfile::tempdir().unwrap();

        assert!(!test_hooks::should_fail_sync_copy(dir1.path()));
        assert!(!test_hooks::should_fail_sync_copy(dir2.path()));

        {
            let _guard = test_hooks::fail_sync_source_tree_copy_for_workspace(dir1.path());
            // dir2 must not be affected
            assert!(!test_hooks::should_fail_sync_copy(dir2.path()));
            // dir1 should trigger and consume
            assert!(test_hooks::should_fail_sync_copy(dir1.path()));
            // after consuming, dir1 returns false
            assert!(!test_hooks::should_fail_sync_copy(dir1.path()));
        }

        // After guard drops, still false
        assert!(!test_hooks::should_fail_sync_copy(dir1.path()));

        // Check that drop resets even without consuming
        {
            let _guard = test_hooks::fail_sync_source_tree_copy_for_workspace(dir1.path());
        }
        assert!(!test_hooks::should_fail_sync_copy(dir1.path()));
    }
    fn write_cli_recovery_binding(root: &Path, run_key: &str) {
        let dir = root.join(".commandagent/evidence");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("cli-case-binding.json"),
            serde_json::json!({
                "entry": "src/app/main.py",
                "cases": [
                    {"id": "normal", "args": [], "expected_stdout": ["app:hello"], "source": "README.md:4"},
                    {"id": "invalid", "args": ["--anvil-invalid-probe"], "expected_stdout": [], "source": "contract:deterministic-invalid-option"}
                ],
                "run_key": run_key
            })
            .to_string(),
        )
        .unwrap();
    }

    #[test]
    fn prepare_treatment_carries_cli_binding_for_the_same_run_and_records_outcome() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src/app")).unwrap();
        std::fs::write(dir.path().join("src/app/main.py"), "print('ok')\n").unwrap();
        std::fs::create_dir_all(dir.path().join(".commandagent")).unwrap();
        let events = dir.path().join(".commandagent/events.jsonl");
        std::fs::write(&events, "{\"event\":\"run_start\"}\n").unwrap();
        let key = crate::planner::profiles::python_cli::runtime::run_key_for_events_file(&events)
            .unwrap();
        write_cli_recovery_binding(dir.path(), &key);
        let captured = capture_for_transaction(dir.path(), 1).unwrap();
        let treatment = prepare_treatment(dir.path(), &captured, 1).unwrap();

        let carried = treatment.join(".commandagent/evidence/cli-case-binding.json");
        assert!(carried.is_file());
        assert_eq!(
            std::fs::read(&carried).unwrap(),
            std::fs::read(
                dir.path()
                    .join(".commandagent/evidence/cli-case-binding.json")
            )
            .unwrap()
        );
        let record: serde_json::Value = serde_json::from_slice(
            &std::fs::read(treatment.join(RECOVERY_CARRY_EVIDENCE)).unwrap(),
        )
        .unwrap();
        assert_eq!(record["outcome"], "carried");
        assert_eq!(record["carried"], true);
        assert_eq!(record["run_key"], key);
    }

    #[test]
    fn prepare_treatment_does_not_carry_cli_binding_from_another_run_or_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src/app")).unwrap();
        std::fs::write(dir.path().join("src/app/main.py"), "print('ok')\n").unwrap();
        std::fs::create_dir_all(dir.path().join(".commandagent")).unwrap();
        let events = dir.path().join(".commandagent/events.jsonl");
        std::fs::write(&events, "{\"event\":\"run_start\"}\n").unwrap();
        let first_key =
            crate::planner::profiles::python_cli::runtime::run_key_for_events_file(&events)
                .unwrap();
        std::fs::write(
            &events,
            "{\"event\":\"run_start\"}\n{\"event\":\"run_start\"}\n",
        )
        .unwrap();
        let next_key =
            crate::planner::profiles::python_cli::runtime::run_key_for_events_file(&events)
                .unwrap();
        assert_ne!(first_key, next_key);
        write_cli_recovery_binding(dir.path(), &first_key);
        let captured = capture_for_transaction(dir.path(), 1).unwrap();
        let treatment = prepare_treatment(dir.path(), &captured, 1).unwrap();

        assert!(
            !treatment
                .join(".commandagent/evidence/cli-case-binding.json")
                .exists()
        );
        let record: serde_json::Value = serde_json::from_slice(
            &std::fs::read(treatment.join(RECOVERY_CARRY_EVIDENCE)).unwrap(),
        )
        .unwrap();
        assert_eq!(record["outcome"], "run_key_mismatch");

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("app.py"), "pass\n").unwrap();
        let captured = capture_for_transaction(dir.path(), 1).unwrap();
        let treatment = prepare_treatment(dir.path(), &captured, 1).unwrap();
        let record: serde_json::Value = serde_json::from_slice(
            &std::fs::read(treatment.join(RECOVERY_CARRY_EVIDENCE)).unwrap(),
        )
        .unwrap();
        assert_eq!(record["outcome"], "missing");
    }

    #[test]
    fn prepare_treatment_leaves_legacy_cli_main_evidence_copy_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("cli")).unwrap();
        std::fs::write(dir.path().join("cli/main.py"), "print('ok')\n").unwrap();
        std::fs::create_dir_all(dir.path().join("evidence")).unwrap();
        std::fs::write(
            dir.path().join("evidence/cli-case-binding.json"),
            r#"{"entry":"cli/main.py","cases":[]}"#,
        )
        .unwrap();
        let captured = capture_for_transaction(dir.path(), 1).unwrap();
        let treatment = prepare_treatment(dir.path(), &captured, 1).unwrap();

        assert_eq!(
            std::fs::read_to_string(treatment.join("evidence/cli-case-binding.json")).unwrap(),
            r#"{"entry":"cli/main.py","cases":[]}"#
        );
    }
}
