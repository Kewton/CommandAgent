use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use axum::Router;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use clap::{CommandFactory, Parser, ValueEnum};

#[path = "gui_server/api.rs"]
mod api;
#[path = "gui_server/delegate.rs"]
mod delegate;
#[path = "gui_server/directives.rs"]
mod directives;
#[path = "gui_server/error_response.rs"]
mod error_response;
#[path = "gui_server/extensions.rs"]
mod extensions;
#[path = "gui_server/gate_one.rs"]
mod gate_one;
#[path = "gui_server/gui_contract.rs"]
mod gui_contract;
#[path = "gui_server/pack_catalog.rs"]
mod pack_catalog;
#[path = "gui_server/preflight.rs"]
mod preflight;
#[path = "gui_server/profile_extensions.rs"]
mod profile_extensions;
#[path = "gui_server/public_projection.rs"]
mod public_projection;
#[path = "gui_server/recovery_runs.rs"]
mod recovery_runs;
#[path = "gui_server/runtime_status.rs"]
mod runtime_status;
#[path = "gui_server/session_diagnostics.rs"]
mod session_diagnostics;
#[path = "gui_server/session_files.rs"]
mod session_files;
#[path = "gui_server/session_index.rs"]
mod session_index;
#[path = "gui_server/session_paths.rs"]
mod session_paths;
#[path = "gui_server/session_recovery.rs"]
mod session_recovery;
#[path = "gui_server/session_tasks.rs"]
mod session_tasks;
#[path = "gui_server/sessions.rs"]
mod sessions;
#[path = "gui_server/static_files.rs"]
mod static_files;
#[path = "gui_server/trial_access.rs"]
mod trial_access;
#[path = "gui_server/trial_options.rs"]
mod trial_options;
#[path = "gui_server/trial_process.rs"]
mod trial_process;
#[path = "gui_server/workspace_policy.rs"]
mod workspace_policy;

const DEFAULT_RUNS_ROOT: &str = "workspace/management/runs";
const DEFAULT_BENCH_ROOT: &str = "workspace/management/bench";

#[derive(Debug, Clone)]
pub struct AppState {
    pub repository_root: PathBuf,
    pub runs_root: PathBuf,
    pub runs_root_alias: PathBuf,
    pub bench_root: PathBuf,
    pub bench_root_alias: PathBuf,
    pub static_root: PathBuf,
    pub base_path: String,
    pub commandagent_bin: PathBuf,
    pub ollama_host: String,
    pub lm_studio_host: String,
    pub openai_compatible: Option<trial_options::OpenAiCompatibleEndpoint>,
    pub extension_root: Option<PathBuf>,
    pub trial_access: trial_access::TrialAccess,
    pub trial_processes: trial_process::TrialProcesses,
    pub trial_workspace: workspace_policy::TrialWorkspace,
}

#[derive(Debug, Parser)]
#[command(about = "Serve the CommandAgent management dashboard")]
struct Arguments {
    #[arg(long, default_value_t = 4173)]
    port: u16,
    #[arg(long, default_value = "/")]
    base_path: String,
    #[arg(long, default_value = "gui/out")]
    static_dir: PathBuf,
    #[arg(long, default_value = ".")]
    repository_root: PathBuf,
    #[arg(long)]
    execution_root: Option<PathBuf>,
    #[arg(long)]
    extension_root: Option<PathBuf>,
    #[arg(
        long,
        help = "Set the repository runs/bands root (default: the managed runs path below --repository-root)."
    )]
    runs_root: Option<PathBuf>,
    #[arg(
        long,
        help = "Set the repository bench suites root (default: the managed bench path below --repository-root)."
    )]
    bench_root: Option<PathBuf>,
    #[arg(long, value_enum, default_value = "off")]
    trial_token_auth: TrialTokenAuthArg,
    #[arg(long)]
    commandagent_bin: Option<PathBuf>,
    #[arg(
        long,
        default_value = "http://localhost:11434",
        help = "Set the Ollama server base URL used for model discovery and delegated runs."
    )]
    ollama_host: String,
    #[arg(
        long,
        default_value = "http://localhost:1234",
        help = "Set the LM Studio base URL used for model discovery and delegated runs."
    )]
    lm_studio_host: String,
    #[arg(
        long,
        help = "Set the pinned OpenAI-compatible (vLLM / CommandInfer) base URL for delegated Trial runs."
    )]
    openai_compatible_base_url: Option<String>,
    #[arg(
        long,
        requires = "openai_compatible_base_url",
        help = "Name the server environment variable that holds the pinned OpenAI-compatible API key."
    )]
    openai_compatible_api_key_env: Option<String>,
    #[arg(
        long,
        requires = "openai_compatible_base_url",
        help = "Set the pinned OpenAI-compatible context budget."
    )]
    openai_compatible_context_budget: Option<usize>,
    #[arg(long, conflicts_with = "check")]
    init: bool,
    #[arg(long)]
    check: bool,
    #[arg(long, requires = "check")]
    json: bool,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum TrialTokenAuthArg {
    On,
    Off,
}

impl TrialTokenAuthArg {
    fn is_enabled(self) -> bool {
        matches!(self, Self::On)
    }
}

fn main() {
    commandagent::install_process_panic_hook();
    commandagent::startup_credentials::bootstrap_gui();
    commandagent::config::credentials_store::init_snapshot_from_process_home();
    commandagent::startup_credentials::init_terminal_redaction_base(
        commandagent::startup_credentials::GUI_API_KEY_ENV_FLAG,
    );
    match serve() {
        Ok(()) => {}
        Err(error) => {
            commandagent::write_gui_final_error_line(&error);
            std::process::exit(1);
        }
    }
}

#[tokio::main]
async fn serve() -> anyhow::Result<()> {
    let mut arguments = match Arguments::try_parse() {
        Ok(arguments) => arguments,
        Err(error) => {
            let command = Arguments::command();
            commandagent::exit_with_redacted_clap_error(error, &command)
        }
    };
    if arguments.init {
        initialize_defaults(&mut arguments)?;
    }
    let ollama_host = trial_options::normalize_model_host(
        &arguments.ollama_host,
        commandagent::config::Provider::Ollama,
    )?;
    let lm_studio_host = trial_options::normalize_model_host(
        &arguments.lm_studio_host,
        commandagent::config::Provider::LmStudio,
    )?;
    let openai_compatible = openai_compatible_endpoint(&arguments)?;
    commandagent::startup_credentials::record_terminal_redaction_key_env(
        openai_compatible
            .as_ref()
            .and_then(|endpoint| endpoint.api_key_env.as_deref()),
    );
    if arguments.check || arguments.init {
        let report = preflight::Report::run(&arguments);
        let passed = report.passed();
        if arguments.json {
            println!("{}", serde_json::to_string_pretty(&report)?);
        } else {
            report.print_human();
        }
        if !passed {
            bail!("preflight checks failed");
        }
        if arguments.check {
            return Ok(());
        }
    }
    let base_path = normalize_base_path(&arguments.base_path)?;
    let repository_root = arguments.repository_root.canonicalize().with_context(|| {
        format!(
            "canonicalize repository root {}",
            arguments.repository_root.display()
        )
    })?;
    let (runs_root, runs_root_alias) = resolve_archive_root(
        &repository_root,
        arguments.runs_root.as_deref(),
        DEFAULT_RUNS_ROOT,
        "runs",
    )?;
    let (bench_root, bench_root_alias) = resolve_archive_root(
        &repository_root,
        arguments.bench_root.as_deref(),
        DEFAULT_BENCH_ROOT,
        "bench",
    )?;
    let trial_workspace = workspace_policy::TrialWorkspace::configure(
        &repository_root,
        arguments.execution_root.as_deref(),
    )?;
    if let Some(execution_root) = trial_workspace.configured_path() {
        workspace_policy::ensure_disjoint(&runs_root, execution_root).with_context(|| {
            format!(
                "runs root must be disjoint from the trial execution root: runs_root={}, execution_root={}",
                runs_root.display(),
                execution_root.display()
            )
        })?;
        workspace_policy::ensure_disjoint(&bench_root, execution_root).with_context(|| {
            format!(
                "bench root must be disjoint from the trial execution root: bench_root={}, execution_root={}",
                bench_root.display(),
                execution_root.display()
            )
        })?;
    }
    let extension_root = arguments
        .extension_root
        .as_deref()
        .map(|path| {
            commandagent::planner::pack::SupplyRoot::open(path)
                .map(|root| root.root().to_path_buf())
                .with_context(|| format!("open extension root {}", path.display()))
        })
        .transpose()?;
    if let Some(extension_root) = extension_root.as_deref() {
        workspace_policy::ensure_disjoint(&repository_root, extension_root)?;
        if let Some(execution_root) = trial_workspace.configured_path() {
            workspace_policy::ensure_disjoint(execution_root, extension_root)?;
        }
        commandagent::planner::extension_profiles::register(extension_root).with_context(|| {
            format!(
                "load draft profiles from extension root {}",
                extension_root.display()
            )
        })?;
    }
    let commandagent_bin = resolve_commandagent_bin(&arguments, &repository_root);
    let execution_root_summary = trial_workspace
        .configured_path()
        .map_or_else(|| "-".to_string(), |path| path.display().to_string());
    let extension_root_summary = extension_root
        .as_deref()
        .map_or_else(|| "-".to_string(), |path| path.display().to_string());
    let approved_pack_count = preflight::count_packs(Some(&repository_root));
    let local_pack_count = preflight::count_packs(extension_root.as_deref());
    let address = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), arguments.port);
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .with_context(|| format!("bind {address}"))?;
    let actual = listener.local_addr().context("read bound address")?;
    let trial_access = trial_access::TrialAccess::from_environment_on_port(
        trial_workspace.is_enabled(),
        arguments.trial_token_auth.is_enabled(),
        actual.port(),
    )?;
    public_projection::configure_openai_compatible_key_env(
        openai_compatible
            .as_ref()
            .and_then(|endpoint| endpoint.api_key_env.clone()),
    );
    let state = AppState {
        repository_root,
        runs_root,
        runs_root_alias,
        bench_root,
        bench_root_alias,
        static_root: arguments.static_dir,
        base_path: base_path.clone(),
        commandagent_bin,
        ollama_host,
        lm_studio_host,
        openai_compatible,
        extension_root: extension_root.clone(),
        trial_access,
        trial_processes: trial_process::TrialProcesses::new(),
        trial_workspace,
    };
    let dashboard = dashboard_router();
    let app = if base_path == "/" {
        dashboard
    } else {
        Router::new()
            .route(&format!("{base_path}/"), get(static_files::serve))
            .nest(&base_path, dashboard)
    }
    .with_state(state.clone())
    .layer(middleware::from_fn_with_state(state, require_allowed_host));
    println!(
        "gui_server listening on http://{}:{}{}",
        actual.ip(),
        actual.port(),
        display_base_path(&base_path)
    );
    println!(
        "gui_server auth={} execution_root={} extension_root={} packs={}/{} (approved/local)",
        if arguments.trial_token_auth.is_enabled() {
            "on"
        } else {
            "off"
        },
        execution_root_summary,
        extension_root_summary,
        approved_pack_count,
        local_pack_count
    );
    axum::serve(listener, app)
        .await
        .context("serve dashboard")?;
    Ok(())
}

fn initialize_defaults(arguments: &mut Arguments) -> anyhow::Result<()> {
    if arguments.execution_root.is_none() || arguments.extension_root.is_none() {
        let data_root = gui_data_root()?;
        if arguments.execution_root.is_none() {
            let execution_root = data_root.join("trial-workspace");
            prepare_private_root(&execution_root)?;
            arguments.execution_root = Some(execution_root);
        }
        if arguments.extension_root.is_none() {
            let extension_root = data_root.join("extensions");
            prepare_private_root(&extension_root)?;
            arguments.extension_root = Some(extension_root);
        }
    }
    if arguments.commandagent_bin.is_none() {
        let repository_root = arguments
            .repository_root
            .canonicalize()
            .unwrap_or_else(|_| arguments.repository_root.clone());
        arguments.commandagent_bin = discover_commandagent(&repository_root);
    }
    Ok(())
}

fn gui_data_root() -> anyhow::Result<PathBuf> {
    if let Some(root) = std::env::var_os("XDG_DATA_HOME").filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(root).join("commandagent"));
    }
    let home = std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .context("HOME is unset; set HOME or XDG_DATA_HOME before using --init")?;
    Ok(PathBuf::from(home)
        .join(".local")
        .join("share")
        .join("commandagent"))
}

fn prepare_private_root(root: &Path) -> anyhow::Result<()> {
    if std::fs::symlink_metadata(root).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        bail!(
            "refusing to initialize private GUI root through symlink {}",
            root.display()
        );
    }
    std::fs::create_dir_all(root)
        .with_context(|| format!("create private GUI root {}", root.display()))?;
    if !root.is_dir() {
        bail!("private GUI root is not a directory: {}", root.display());
    }
    set_private_permissions(root)?;
    Ok(())
}

#[cfg(unix)]
fn set_private_permissions(root: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700))
        .with_context(|| format!("set private permissions on {}", root.display()))
}

#[cfg(not(unix))]
fn set_private_permissions(_: &Path) -> anyhow::Result<()> {
    Ok(())
}

fn resolve_archive_root(
    repository_root: &Path,
    configured: Option<&Path>,
    default_relative: &str,
    label: &str,
) -> anyhow::Result<(PathBuf, PathBuf)> {
    let path = match configured {
        Some(path) if path.is_absolute() => path.to_path_buf(),
        Some(path) => std::env::current_dir()
            .unwrap_or_else(|_| repository_root.to_path_buf())
            .join(path),
        None => repository_root.join(default_relative),
    };
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_symlink() => match std::fs::metadata(&path) {
            Ok(followed) if followed.is_dir() => {}
            Ok(_) => bail!("{label} root must be a directory: {}", path.display()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                bail!(
                    "{label} root must not be a dangling symlink: {}",
                    path.display()
                );
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("inspect {label} root {}", path.display()));
            }
        },
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => bail!("{label} root must be a directory: {}", path.display()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let resolved = resolve_missing_archive_root(&path, label)?;
            eprintln!(
                "gui_server: {label} root {} does not exist; serving the empty archive state",
                path.display()
            );
            return Ok((resolved, path));
        }
        Err(error) => {
            return Err(error).with_context(|| format!("inspect {label} root {}", path.display()));
        }
    }
    let resolved = path
        .canonicalize()
        .with_context(|| format!("canonicalize {label} root {}", path.display()))?;
    Ok((resolved, path))
}

fn resolve_missing_archive_root(path: &Path, label: &str) -> anyhow::Result<PathBuf> {
    if path
        .components()
        .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        bail!(
            "{label} root path must not contain '..': {}",
            path.display()
        );
    }
    let mut missing = Vec::new();
    let mut current = path;
    loop {
        match std::fs::symlink_metadata(current) {
            Ok(metadata) => {
                match std::fs::metadata(current) {
                    Ok(followed) if followed.is_dir() => {}
                    Ok(_) => bail!(
                        "{label} root ancestor must be a directory: {}",
                        current.display()
                    ),
                    Err(error)
                        if error.kind() == std::io::ErrorKind::NotFound
                            && metadata.file_type().is_symlink() =>
                    {
                        bail!(
                            "{label} root must not contain a dangling symlink: {}",
                            current.display()
                        );
                    }
                    Err(error) => {
                        return Err(error).with_context(|| {
                            format!("inspect {label} root ancestor {}", current.display())
                        });
                    }
                }
                let mut resolved = current.canonicalize().with_context(|| {
                    format!("canonicalize {label} root ancestor {}", current.display())
                })?;
                for component in missing.into_iter().rev() {
                    resolved.push(component);
                }
                return Ok(resolved);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let Some(name) = current.file_name() else {
                    bail!("{label} root has no existing ancestor: {}", path.display());
                };
                missing.push(name.to_os_string());
                let Some(parent) = current.parent() else {
                    bail!("{label} root has no existing ancestor: {}", path.display());
                };
                current = parent;
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("inspect {label} root ancestor {}", current.display())
                });
            }
        }
    }
}

fn discover_commandagent(repository_root: &Path) -> Option<PathBuf> {
    let executable = format!("commandagent{}", std::env::consts::EXE_SUFFIX);
    let beside_server = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(|parent| parent.join(&executable)));
    let release = repository_root
        .join("target")
        .join("release")
        .join(&executable);
    beside_server
        .into_iter()
        .chain(std::iter::once(release))
        .chain(
            std::env::var_os("PATH")
                .into_iter()
                .flat_map(|value| std::env::split_paths(&value).collect::<Vec<_>>())
                .map(|directory| directory.join(&executable)),
        )
        .find(|candidate| candidate.is_file())
}

fn resolve_commandagent_bin(arguments: &Arguments, repository_root: &Path) -> PathBuf {
    let configured = arguments.commandagent_bin.as_deref().unwrap_or_else(|| {
        if arguments.init {
            Path::new("target/release/commandagent")
        } else {
            Path::new("target/debug/commandagent")
        }
    });
    if configured.is_absolute() {
        configured.to_path_buf()
    } else {
        repository_root.join(configured)
    }
}

/// Reject a request whose `Host` is not exactly a permitted authority before
/// any route handler runs. This covers read-only evidence routes as well as
/// mutations, and applies below a configured base path too.
async fn require_allowed_host(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    if state
        .trial_access
        .authorize_host(request.headers())
        .is_err()
    {
        return error_response::GuiError::new(
            StatusCode::FORBIDDEN,
            "trial_host_not_allowed",
            "trial request host is not allowed",
        )
        .into_response();
    }
    next.run(request).await
}

async fn rewrite_stale_endpoint_refusal(request: Request, next: Next) -> Response {
    let response = next.run(request).await;
    if response.status() != StatusCode::INTERNAL_SERVER_ERROR {
        return response;
    }
    let (parts, body) = response.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, 1024 * 1024).await else {
        return Response::from_parts(parts, axum::body::Body::empty());
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Response::from_parts(parts, axum::body::Body::from(bytes));
    };
    let stale = value.get("code").and_then(serde_json::Value::as_str)
        == Some("trial_internal_error")
        && value
            .get("error")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|error| error.contains(delegate::CONFIRMED_ENDPOINT_STALE));
    if !stale {
        return Response::from_parts(parts, axum::body::Body::from(bytes));
    }
    let mut value = value;
    if let Some(object) = value.as_object_mut() {
        object.insert(
            "code".to_string(),
            serde_json::Value::String("trial_confirmation_stale".to_string()),
        );
    }
    (StatusCode::PRECONDITION_FAILED, axum::Json(value)).into_response()
}

fn dashboard_router() -> Router<AppState> {
    Router::new()
        .route("/", get(static_files::serve))
        .route("/api/runs", get(api::runs))
        .route("/api/runs/{id}", get(api::run_detail))
        .route("/api/runs/{id}/evidence", get(api::run_evidence))
        .route("/api/bands", get(api::bands))
        .route("/api/maps", get(api::maps))
        .route("/api/maps/score-time.svg", get(api::score_time_map))
        .route("/api/packs", get(api::packs))
        .route("/api/contracts", get(api::contracts))
        .route("/api/suites", get(api::suites))
        .route("/api/reports", get(api::reports))
        .route("/api/reports/view", get(api::report_content))
        .route("/api/trial-options", get(trial_options::get))
        .route(
            "/api/provider-models",
            get(trial_options::get_provider_models),
        )
        .route("/api/band-means", get(api::band_means))
        .route("/api/pack-options", get(trial_options::get_packs))
        .route(
            "/api/extensions/packs",
            get(extensions::list)
                .post(extensions::stage)
                .layer(DefaultBodyLimit::max(extensions::MAX_BODY_BYTES)),
        )
        .route(
            "/api/extensions/packs/{id}/{version}",
            get(extensions::detail),
        )
        .route(
            "/api/extensions/packs/{id}/{version}/verify",
            post(extensions::verify),
        )
        .route(
            "/api/extensions/packs/{id}/{version}/pin",
            post(extensions::pin).layer(DefaultBodyLimit::max(extensions::MAX_BODY_BYTES)),
        )
        .route(
            "/api/extensions/packs/{id}/{version}/retire",
            post(extensions::retire),
        )
        .route("/api/extensions/profiles", get(profile_extensions::list))
        .route(
            "/api/extensions/profiles/preview",
            post(profile_extensions::preview)
                .layer(DefaultBodyLimit::max(profile_extensions::MAX_BODY_BYTES)),
        )
        .route(
            "/api/extensions/profiles/register",
            post(profile_extensions::register)
                .layer(DefaultBodyLimit::max(profile_extensions::MAX_BODY_BYTES)),
        )
        .route("/api/runtime-status", get(runtime_status::get))
        .route("/api/session-proposals", post(gate_one::proposal))
        .route("/api/trial-workspace", get(sessions::workspace_status))
        .route(
            "/api/sessions",
            get(session_index::list).post(delegate::create),
        )
        .route("/api/sessions/{id}", get(sessions::status))
        .route("/api/sessions/{id}/stop", post(trial_process::stop))
        .route("/api/sessions/{id}/paths", get(session_paths::get))
        .route(
            "/api/sessions/{id}/artifacts",
            get(session_files::artifacts),
        )
        .route("/api/sessions/{id}/events", get(session_files::events))
        .route(
            "/api/sessions/{id}/recovery-document",
            get(session_recovery::get),
        )
        .route(
            "/api/sessions/{id}/recovery-runs",
            post(recovery_runs::propose),
        )
        .route(
            "/api/sessions/{id}/recovery-runs/{hash}",
            post(recovery_runs::confirm).layer(middleware::from_fn(rewrite_stale_endpoint_refusal)),
        )
        .route("/api/sessions/{id}/directives", post(directives::propose))
        .route(
            "/api/sessions/{id}/directives/check-again",
            post(directives::check_again),
        )
        .route(
            "/api/sessions/{id}/directives/{hash}",
            post(directives::confirm).layer(middleware::from_fn(rewrite_stale_endpoint_refusal)),
        )
        .fallback(static_files::serve)
}

fn openai_compatible_endpoint(
    arguments: &Arguments,
) -> anyhow::Result<Option<trial_options::OpenAiCompatibleEndpoint>> {
    let Some(base_url) = arguments.openai_compatible_base_url.as_deref() else {
        return Ok(None);
    };
    let base_url = commandagent::config::normalize_openai_compatible_base_url(base_url)
        .map_err(|error| anyhow::anyhow!("--openai-compatible-base-url: {error}"))?;
    let normalized_again = commandagent::config::normalize_openai_compatible_base_url(&base_url)
        .map_err(|error| anyhow::anyhow!("--openai-compatible-base-url: {error}"))?;
    if normalized_again != base_url {
        bail!("--openai-compatible-base-url must not contain more than one trailing /v1");
    }
    let context_budget = match arguments.openai_compatible_context_budget {
        Some(0) => bail!("--openai-compatible-context-budget must be greater than 0"),
        Some(value) => value,
        None => commandagent::config::DEFAULT_CONTEXT_BUDGET,
    };
    let api_key_env = match arguments.openai_compatible_api_key_env.as_deref() {
        Some(value) => {
            let name = commandagent::config::validate_api_key_env_name(value)
                .map_err(|error| anyhow::anyhow!("--openai-compatible-api-key-env: {error}"))?;
            if commandagent::startup_credentials::gui_key_env_name_refused(&name)
                || delegate::is_refused_key_env_name(&name)
            {
                bail!("--openai-compatible-api-key-env is not an allowed provider key variable");
            }
            if !commandagent::startup_credentials::is_registrable_name(&name) {
                bail!(
                    "--openai-compatible-api-key-env variable name must be at least 8 characters and must not be a reserved or fixed identifier"
                );
            }
            if base_url.contains(&name) {
                bail!(
                    "--openai-compatible-base-url must not contain the configured API key variable name or value"
                );
            }
            if !commandagent::startup_credentials::is_present(&name) {
                bail!("--openai-compatible-api-key-env has no value in the server environment");
            }
            if !commandagent::startup_credentials::is_registrable_secret(&name) {
                bail!("--openai-compatible-api-key-env has a value the GUI secret catalog refuses");
            }
            if commandagent::startup_credentials::value_occurs_in(&name, &base_url) {
                bail!(
                    "--openai-compatible-base-url must not contain the configured API key variable name or value"
                );
            }
            Some(name)
        }
        None => None,
    };
    Ok(Some(trial_options::OpenAiCompatibleEndpoint {
        base_url,
        api_key_env,
        context_budget,
    }))
}

fn normalize_base_path(value: &str) -> anyhow::Result<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed == "/" {
        return Ok("/".to_string());
    }
    if !trimmed.starts_with('/')
        || trimmed.ends_with('/')
        || trimmed.contains("//")
        || trimmed.contains("..")
        || trimmed.contains(['?', '#'])
    {
        bail!("--base-path must be '/' or an absolute path without a trailing slash")
    }
    Ok(trimmed.to_string())
}

fn display_base_path(base_path: &str) -> String {
    if base_path == "/" {
        "/".to_string()
    } else {
        format!("{base_path}/")
    }
}
