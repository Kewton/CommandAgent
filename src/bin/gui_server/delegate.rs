use std::path::Path;
use std::process::{Child, Command, Stdio};

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use commandagent::planner::pack::catalog::PackLocator;
use commandagent::tui::boundary_shell::confirmation::{ConfirmationIdentity, PackSelection};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::AppState;
use super::gate_one::{SessionSpec, gate_one, invalid_working_directory};
use super::session_paths::{SessionPaths, relative_path};
use super::sessions::{SessionError, bad_request, internal, require_trial, workspace_conflict};
use super::workspace_policy::TrialWorkspace;

const DELEGATE_PARENT_ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "HOME",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TERM",
    "TMPDIR",
    "TZ",
    "USER",
    "LOGNAME",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "LM_STUDIO_API_TOKEN",
];
const DELEGATE_PARENT_KEY_NAMES: [&str; 3] =
    ["OPENAI_API_KEY", "GEMINI_API_KEY", "LM_STUDIO_API_TOKEN"];

pub(super) fn is_refused_key_env_name(name: &str) -> bool {
    name == "GUI_TRIAL_TOKEN"
        || name == "GUI_TRIAL_ALLOWED_ORIGINS"
        || (DELEGATE_PARENT_ENV_ALLOWLIST.contains(&name)
            && !DELEGATE_PARENT_KEY_NAMES.contains(&name))
}
const DELEGATION_WORKSPACE_CHANGED: &str = "Gate 1 workspace changed before CLI delegation";
const CONTINUATION_WORKSPACE_CHANGED: &str = "Gate 1 workspace changed before CLI continuation";
const RECOVERY_WORKSPACE_CHANGED: &str = "Gate 1 workspace changed before Recovery Run";
pub(super) const CONFIRMED_ENDPOINT_STALE: &str =
    "openai-compatible endpoint changed since Gate 1 confirmation";
pub(super) const DELEGATE_PERMISSION_POLICY: &str = "read,write,bash:verify";
/// Fixed flags every delegated CLI invocation starts with. `--sandbox required`
/// (issue #656, decision 4) makes a delegated run fail honestly with
/// `bash_sandbox_unavailable` when the OS write sandbox cannot be applied, for
/// example inside a nested sandbox, instead of silently continuing with lexical
/// checks only.
const DELEGATE_FIXED_ARGS: &[&str] = &[
    "--allow",
    DELEGATE_PERMISSION_POLICY,
    "--sandbox",
    "required",
    "--quiet",
    "--footer",
    "off",
    "--stream",
    "off",
    "--no-preset",
];
const PACK_DIRECTORY_ENV: &str = "COMMANDAGENT_PACK_DIRECTORY";
const PACK_ID_ENV: &str = "COMMANDAGENT_PACK_ID";
const PACK_VERSION_ENV: &str = "COMMANDAGENT_PACK_VERSION";
const PACK_HASH_ENV: &str = "COMMANDAGENT_PACK_HASH";

pub(super) fn check_binary(path: &Path) -> anyhow::Result<String> {
    let mut command = Command::new(path);
    command.env_clear();
    restore_allowed_environment(&mut command);
    // A version needs no credential, so this child's exec-time environment holds none.
    for name in commandagent::startup_credentials::BUILT_IN_CREDENTIAL_NAMES {
        command.env_remove(name);
    }
    let output = command
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .map_err(|cause| anyhow::anyhow!("run {} --version: {cause}", path.display()))?;
    if !output.status.success() {
        anyhow::bail!("{} --version exited with {}", path.display(), output.status);
    }
    let version = String::from_utf8(output.stdout)
        .map_err(|_| anyhow::anyhow!("{} --version returned non-UTF-8 output", path.display()))?;
    let version = version.trim();
    if version.is_empty() {
        anyhow::bail!("{} --version returned no output", path.display());
    }
    Ok(version.to_string())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateSessionRequest {
    #[serde(flatten)]
    spec: SessionSpec,
    confirmation_hash: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct CreatedSession {
    id: String,
    process_generation: String,
    started_epoch_seconds: u64,
    gate: &'static str,
    status: &'static str,
    events_path: String,
}

pub async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<CreateSessionRequest>,
) -> Result<impl IntoResponse, SessionError> {
    let workspace = require_trial(&state, &headers, true)?;
    let Some(confirmation_hash) = request.confirmation_hash.as_deref() else {
        return Err(super::error_response::GuiError::new(
            StatusCode::PRECONDITION_REQUIRED,
            "trial_confirmation_required",
            "Gate 1 confirmation_hash is required before dispatch",
        ));
    };
    let id = Uuid::now_v7().to_string();
    let paths = SessionPaths::new(&workspace, &id, request.spec.working_directory.as_deref())
        .map_err(|_| invalid_working_directory())?;
    let gate_workspace = paths.gate_workspace(&workspace).to_path_buf();
    let (mut shell, identity, _) = gate_one(
        &state,
        &request.spec,
        &gate_workspace,
        paths.confirmation_root(),
    )?;
    let expected_hash = identity.card_hash().map_err(internal)?;
    if confirmation_hash != expected_hash {
        return Err(super::error_response::GuiError::new(
            StatusCode::PRECONDITION_FAILED,
            "trial_confirmation_stale",
            "Gate 1 card changed; request and confirm the current card",
        ));
    }
    state
        .trial_workspace
        .acquire(&id)
        .map_err(workspace_conflict)?;
    if let Err(error) = shell.confirm(confirmation_hash) {
        state.trial_workspace.cancel_start(&id);
        return Err(bad_request(error));
    }
    if let Err(error) = paths.persist_working_directory() {
        state.trial_workspace.cancel_start(&id);
        let _ = paths.rollback_unstarted();
        return Err(internal(error));
    }
    let events_path = paths.events_path();
    let process_generation = super::trial_process::TrialProcesses::new_generation();
    let dispatch = shell.dispatch(|confirmed| {
        let (process, child) = spawn_cli(&state, &paths, confirmed, &id, &process_generation)?;
        monitor_cli(
            state.trial_workspace.clone(),
            state.trial_processes.clone(),
            id.clone(),
            events_path.clone(),
            process,
            child,
        );
        Ok("delegated".to_string())
    });
    if let Err(error) = dispatch {
        return match paths.rollback_unstarted() {
            Ok(()) => {
                state.trial_workspace.cancel_start(&id);
                Err(internal(format!("{error:#}")))
            }
            Err(rollback_error) => {
                state
                    .trial_workspace
                    .complete_from_events(&id, &events_path);
                Err(internal(format!(
                    "{error:#}; failed to roll back unstarted session {id}: {rollback_error:#}"
                )))
            }
        };
    }
    let started_epoch_seconds =
        super::sessions::started_epoch_seconds(&id, paths.run_root(), &events_path).await;
    Ok((
        StatusCode::ACCEPTED,
        Json(CreatedSession {
            id,
            process_generation,
            started_epoch_seconds,
            gate: "gate_2",
            status: "starting",
            events_path: relative_path(&workspace, &events_path),
        }),
    ))
}

fn spawn_cli(
    state: &AppState,
    paths: &SessionPaths,
    identity: &ConfirmationIdentity,
    session_id: &str,
    generation: &str,
) -> anyhow::Result<(super::trial_process::ProcessIdentity, Child)> {
    paths.create_execution_workspace()?;
    let result = delegated_cli_command(state, paths, identity, DELEGATION_WORKSPACE_CHANGED)
        .and_then(|mut command| {
            super::trial_process::TrialProcesses::prepare_command(&mut command);
            command
                .arg("--ultra-plan-run")
                .arg("--")
                .arg(&identity.request)
                .spawn()
                .map_err(|cause| {
                    anyhow::anyhow!(
                        "failed to spawn delegated CLI binary {}: {cause}",
                        state.commandagent_bin.display()
                    )
                })
        });
    match result {
        Ok(child) => match state.trial_processes.register(
            session_id,
            generation,
            child,
            &paths.events_path(),
        ) {
            Ok(process) => Ok(process),
            Err(error) => match paths.rollback_execution_workspace() {
                Ok(()) => Err(error),
                Err(rollback_error) => Err(anyhow::anyhow!(
                    "{error:#}; failed to roll back session execution workspace: {rollback_error:#}"
                )),
            },
        },
        Err(error) => match paths.rollback_execution_workspace() {
            Ok(()) => Err(error),
            Err(rollback_error) => Err(anyhow::anyhow!(
                "{error:#}; failed to roll back session execution workspace: {rollback_error:#}"
            )),
        },
    }
}

fn monitor_cli(
    lease: TrialWorkspace,
    processes: super::trial_process::TrialProcesses,
    session_id: String,
    events_path: std::path::PathBuf,
    process: super::trial_process::ProcessIdentity,
    child: Child,
) {
    std::thread::spawn(move || {
        let process_tree_gone = match processes.wait(&process, child) {
            Ok(completion) => completion.process_tree_gone,
            Err(error) => {
                eprintln!("GUI delegated CLI wait failed: {error:#}");
                false
            }
        };
        lease.complete_after_process(&session_id, &events_path, process_tree_gone);
    });
}

pub(super) fn spawn_cli_continuation(
    state: &AppState,
    paths: &SessionPaths,
    identity: &ConfirmationIdentity,
    continuation: &commandagent::tui::boundary_shell::directive::DirectiveContinuation,
    session_id: &str,
    generation: &str,
    on_spawned: &mut dyn FnMut(),
) -> anyhow::Result<(super::trial_process::ProcessIdentity, Child)> {
    let mut command =
        delegated_cli_command(state, paths, identity, CONTINUATION_WORKSPACE_CHANGED)?;
    super::trial_process::TrialProcesses::prepare_command(&mut command);
    let child = command
        .arg("--run-ultra-plan")
        .arg(&continuation.plan_path)
        .spawn()?;
    on_spawned();
    state
        .trial_processes
        .register(session_id, generation, child, &paths.events_path())
}

pub(super) fn spawn_cli_recovery(
    state: &AppState,
    paths: &SessionPaths,
    identity: &ConfirmationIdentity,
    recovery: &commandagent::tui::boundary_shell::recovery_run::PersistedRecoveryRun,
    session_id: &str,
    generation: &str,
) -> anyhow::Result<(super::trial_process::ProcessIdentity, Child)> {
    let mut command = delegated_cli_command(state, paths, identity, RECOVERY_WORKSPACE_CHANGED)?;
    super::trial_process::TrialProcesses::prepare_command(&mut command);
    let child = command
        .arg("--run-ultra-plan")
        .arg(recovery.frozen_plan())
        .spawn()?;
    state
        .trial_processes
        .register(session_id, generation, child, &paths.events_path())
}

fn delegated_cli_command(
    state: &AppState,
    paths: &SessionPaths,
    identity: &ConfirmationIdentity,
    workspace_changed_message: &'static str,
) -> anyhow::Result<Command> {
    // Before anything, and before the environment is cleared: the delegated run would not see
    // the run budget, and nothing would count what it sends.
    commandagent::refuse_unmetered_gui_send()?;
    let workspace = state
        .trial_workspace
        .require_current()
        .map_err(anyhow::Error::msg)?;
    let execution_workspace = paths.require_execution_workspace()?;
    if identity.workspace != paths.gate_workspace(&workspace).to_string_lossy() {
        anyhow::bail!(workspace_changed_message);
    }
    let mut command = Command::new(&state.commandagent_bin);
    command.env_clear();
    restore_allowed_environment(&mut command);
    let openai_compatible = confirmed_openai_compatible_endpoint(state, identity)?;
    let confirmed_pack_applied = apply_confirmed_pack(&mut command, state, identity)?;
    command
        .current_dir(&execution_workspace)
        .env("COMMANDAGENT_EVAL_EVENTS", paths.events_path())
        .args(DELEGATE_FIXED_ARGS)
        .arg("--cwd")
        .arg(&execution_workspace)
        .arg("--state-dir")
        .arg(paths.state_root())
        .args(["--ollama-host", &state.ollama_host])
        .args(["--lm-studio-host", &state.lm_studio_host])
        .args(["--profile", identity.profile.as_str()])
        .args(["--intent", identity.intent.as_str()])
        .args(["--provider", identity.pins.executor_provider.as_str()])
        .args(["--model", identity.pins.executor_model.as_str()])
        .args([
            "--planner-provider",
            identity.pins.planner_provider.as_str(),
        ])
        .args(["--planner-model", identity.pins.planner_model.as_str()])
        .args(["--plan-preset", identity.pins.preset.as_str()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if identity.recovery_plan_auto_runs > 0 {
        command
            .arg("--recovery-plan-auto-runs")
            .arg(identity.recovery_plan_auto_runs.to_string());
    }
    if let Some(think) = identity.pins.think {
        command.arg(format!("--think={}", think.as_str()));
    }
    if let Some(endpoint) = openai_compatible {
        command
            .args(["--base-url", endpoint.base_url.as_str()])
            .arg("--context-budget")
            .arg(endpoint.context_budget.to_string());
        if let Some(api_key_env) = endpoint.api_key_env.as_deref() {
            command.args(["--api-key-env", api_key_env]);
            if !DELEGATE_PARENT_ENV_ALLOWLIST.contains(&api_key_env) {
                let value = commandagent::startup_credentials::delegation_env_value(api_key_env);
                let value = value.ok_or_else(|| {
                    anyhow::anyhow!(
                        "the configured openai-compatible api key variable is not present in the server environment"
                    )
                })?;
                command.env(api_key_env, value);
            }
        }
    }
    if !confirmed_pack_applied && let Some(extension_root) = state.extension_root.as_deref() {
        command.arg("--extension-root").arg(extension_root);
    }
    Ok(command)
}

fn confirmed_openai_compatible_endpoint<'a>(
    state: &'a AppState,
    identity: &ConfirmationIdentity,
) -> anyhow::Result<Option<&'a super::trial_options::OpenAiCompatibleEndpoint>> {
    let uses_openai_compatible =
        super::trial_options::is_openai_compatible_provider(&identity.pins.executor_provider)
            || super::trial_options::is_openai_compatible_provider(&identity.pins.planner_provider);
    if !uses_openai_compatible {
        return Ok(None);
    }
    let endpoint = state.openai_compatible.as_ref().ok_or_else(|| {
        anyhow::anyhow!(
            "{CONFIRMED_ENDPOINT_STALE}: --openai-compatible-base-url is not configured"
        )
    })?;
    let confirmed_base_url = identity
        .pins
        .openai_compatible_base_url
        .as_deref()
        .ok_or_else(|| {
            anyhow::anyhow!("{CONFIRMED_ENDPOINT_STALE}: confirmed card does not pin a base URL")
        })?;
    if confirmed_base_url != endpoint.base_url {
        anyhow::bail!(
            "{CONFIRMED_ENDPOINT_STALE}: confirmed base URL differs from the server configuration; request and confirm a new Gate 1 card"
        );
    }
    let confirmed_budget = identity
        .pins
        .openai_compatible_context_budget
        .ok_or_else(|| {
            anyhow::anyhow!(
                "{CONFIRMED_ENDPOINT_STALE}: confirmed card does not pin a context budget"
            )
        })?;
    if confirmed_budget != endpoint.context_budget {
        anyhow::bail!(
            "{CONFIRMED_ENDPOINT_STALE}: confirmed context budget differs from the server configuration; request and confirm a new Gate 1 card"
        );
    }
    Ok(Some(endpoint))
}

pub(super) fn require_confirmed_openai_compatible_endpoint(
    state: &AppState,
    identity: &ConfirmationIdentity,
) -> Result<(), SessionError> {
    confirmed_openai_compatible_endpoint(state, identity)
        .map(|_| ())
        .map_err(|error| {
            super::error_response::GuiError::new(
                StatusCode::PRECONDITION_FAILED,
                "trial_confirmation_stale",
                error.to_string(),
            )
        })
}

fn restore_allowed_environment(command: &mut Command) {
    for name in DELEGATE_PARENT_ENV_ALLOWLIST {
        if let Some(value) = commandagent::startup_credentials::var_os(name) {
            command.env(name, value);
        }
    }
}

fn apply_confirmed_pack(
    command: &mut Command,
    state: &AppState,
    identity: &ConfirmationIdentity,
) -> anyhow::Result<bool> {
    let PackSelection::Pinned {
        id,
        version,
        hash,
        source,
        ..
    } = &identity.pack
    else {
        return Ok(false);
    };
    let locator =
        PackLocator::with_extension_root(&state.repository_root, state.extension_root.clone());
    let located = locator.locate_pinned_from(*source, id, version, Some(hash))?;
    let directory = located.directory;
    let cli_supply_root = match source {
        commandagent::planner::pack::catalog::PackSource::Local => state
            .extension_root
            .clone()
            .ok_or_else(|| anyhow::anyhow!("confirmed local pack requires an extension root"))?,
        commandagent::planner::pack::catalog::PackSource::Admitted
        | commandagent::planner::pack::catalog::PackSource::Repository => {
            state.repository_root.join("packs")
        }
    };
    command
        .args(["--extension-root"])
        .arg(cli_supply_root)
        .args(["--pack", &format!("{id}@{version}")])
        .args(["--pack-hash", hash])
        .env(PACK_DIRECTORY_ENV, directory)
        .env(PACK_ID_ENV, id)
        .env(PACK_VERSION_ENV, version)
        .env(PACK_HASH_ENV, hash);
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Issue #656 decision 4: the delegated CLI must be started with
    /// `--sandbox required` so a GUI run fails honestly when the OS write
    /// sandbox cannot be applied instead of silently dropping it.
    #[test]
    fn delegated_cli_requires_the_os_write_sandbox() {
        assert!(
            DELEGATE_FIXED_ARGS
                .windows(2)
                .any(|pair| pair == ["--sandbox", "required"]),
            "{DELEGATE_FIXED_ARGS:?}"
        );
    }

    #[test]
    fn delegated_cli_isolates_user_default_preset() {
        assert!(
            DELEGATE_FIXED_ARGS.contains(&"--no-preset"),
            "{DELEGATE_FIXED_ARGS:?}"
        );
    }
}
