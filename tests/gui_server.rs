use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use commandagent::planner::pack::catalog::ADMITTED_PACKS;
use commandagent::runtime_paths::runs_dir;
use commandagent::tui::boundary_shell::route::admitted_profiles;
use sha2::{Digest, Sha256};

#[cfg(unix)]
#[path = "support/exec_fixture.rs"]
mod exec_fixture;

#[cfg(unix)]
#[path = "support/gui_wait.rs"]
mod gui_wait;

#[cfg(unix)]
#[path = "support/issue1607_gui_reopen.rs"]
mod issue1607_gui_reopen;

// Issue #541 group 3, "GUI session / file polling": the 17 `gui_server`
// functions below held a raw 3-5s polling bound in 30 places. J (Issue #621)
// converted the 3 stop functions (7 places), the shared
// `wait_for_path` / `wait_for_event` / `wait_for_idle_lease` wrappers, and the
// server-ready line. K (Issue #647) converts the remaining 14 functions
// (23 places) to the same helpers. 7 + 23 = 30; 3 + 14 = 17, no omissions.
//
// J - 3 functions / 7 places
//   gui_stop_is_generation_bound_idempotent_and_records_cli_interruption (2)
//   gui_stop_force_kills_the_exact_process_group_without_false_success (2)
//   gui_stop_targets_the_confirmed_directive_process_generation (3)
// K - 14 functions / 23 places
//   gui_lists_and_proposes_an_external_draft_profile_with_a_local_pack (1)
//   extension_supply_api_enforces_auth_origin_and_the_full_pack_lifecycle (1)
//   later_gate_one_ignores_products_from_an_isolated_session_workspace (1)
//   malformed_session_events_return_a_dedicated_error_code (1)
//   failed_session_projects_exact_interval_and_reads_only_current_recovery_documents (1)
//   recovery_documents_are_readable_when_trial_token_auth_is_off (1)
//   confirmed_session_delegates_with_cli_event_bytes_unchanged (3)
//   selected_working_directory_is_hash_bound_persisted_and_reused_after_restart (2)
//   typed_trial_intents_are_validated_frozen_and_delegated (1)
//   unclassified_nextjs_create_is_unmeasured_confirmed_and_delegated (2)
//   selected_think_is_confirmed_and_delegated_only_for_an_ollama_role (1)
//   recovery_auto_run_limit_is_hash_bound_validated_and_delegated (1)
//   gate_four_recovery_run_requires_confirmation_and_executes_exact_frozen_identity (4)
//   recovery_run_rejects_stale_drift_pending_directive_and_treatment_rejection (3)

const TEST_TRIAL_TOKEN: &str = "commandagent-gui-test-token-000000000001";

/// Explicit test-only upper bound for waiting on a delegated artifact (the
/// events log, environment dump, or argument dump) to reach the exact content
/// the test asserts. It never extends a product timeout.
const DELEGATED_ARTIFACT_TIMEOUT: Duration = Duration::from_secs(5);

/// Explicit test-only upper bound for the draft-pack delegation, whose original
/// bound was three seconds.
const DRAFT_DELEGATION_TIMEOUT: Duration = Duration::from_secs(3);

/// Explicit test-only upper bound for waiting on a session-state transition
/// reported by `GET /api/sessions/{id}`: a gate advancing, the
/// `recovery_auto_run` record, or the failure-explanation projection.
const SESSION_STATE_TIMEOUT: Duration = Duration::from_secs(5);

/// Issue #1045: the fixture writer must report a stage that did not happen.
/// Its child `sh` fails on a target whose parent directory is absent, and the
/// helper panics instead of letting the exec fail later with a less direct
/// message. The retry this replaces (`#338`) is gone with the last in-process
/// write of an executable fixture.
#[cfg(unix)]
#[test]
fn exec_fixture_reports_a_stage_that_fails() {
    let directory = tempfile::tempdir().unwrap();
    let fixture = directory.path().join("absent/fixture.sh");
    let staged = std::panic::catch_unwind(|| {
        exec_fixture::stage(&fixture, Some("#!/bin/sh\nexit 0\n"), "755");
    });
    assert!(staged.is_err(), "a failed stage must not be silent");
    assert!(
        !fixture.exists(),
        "a failed stage wrote {}",
        fixture.display()
    );
}

/// The stage failure the test above sees names the path and the mode; the
/// message is part of the helper's contract, not incidental text.
#[cfg(unix)]
#[test]
fn exec_fixture_names_the_failed_stage_and_mode() {
    let directory = tempfile::tempdir().unwrap();
    let fixture = directory.path().join("absent/fixture.sh");
    let message = stage_panic_message(&fixture, Some("#!/bin/sh\nexit 0\n"));
    assert!(
        message.contains(&format!(
            "stage {} with mode 755 failed:",
            fixture.display()
        )),
        "{message}"
    );
}

/// A child can stop reading stdin before the write ends (here its `cat` cannot
/// create the fixture). The child's status and stderr are still the failure the
/// helper reports; the broken pipe is not a second panic.
#[cfg(unix)]
#[test]
fn exec_fixture_reports_a_child_that_stops_reading_stdin() {
    let directory = tempfile::tempdir().unwrap();
    let fixture = directory.path().join("absent/fixture.sh");
    let contents = "#!/bin/sh\n".repeat(1 << 18);
    let message = stage_panic_message(&fixture, Some(&contents));
    assert!(
        message.contains(&format!(
            "stage {} with mode 755 failed:",
            fixture.display()
        )),
        "{message}"
    );
    let stderr = message
        .split_once("stderr:")
        .map(|(_, stderr)| stderr.trim())
        .expect("the stage failure reports the child's stderr");
    assert!(!stderr.is_empty(), "{message}");
    assert!(stderr.contains("absent"), "{message}");
}

#[cfg(unix)]
fn stage_panic_message(fixture: &std::path::Path, contents: Option<&str>) -> String {
    let staged = std::panic::catch_unwind(|| exec_fixture::stage(fixture, contents, "755"));
    let payload = staged.expect_err("a failed stage must panic");
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| {
            payload
                .downcast_ref::<&str>()
                .map(|text| (*text).to_string())
        })
        .expect("the stage panic carries a message")
}

#[test]
fn gui_server_help_exposes_only_serving_inputs() {
    let output = Command::new(env!("CARGO_BIN_EXE_gui_server"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    for option in [
        "--port",
        "--base-path",
        "--static-dir",
        "--repository-root",
        "--execution-root",
        "--extension-root",
        "--trial-token-auth",
        "--commandagent-bin",
        "--ollama-host",
        "--lm-studio-host",
        "--init",
        "--check",
        "--json",
    ] {
        assert!(help.contains(option), "missing {option}: {help}");
    }
    for forbidden in ["--provider", "--model", "mutation"] {
        assert!(!help.to_lowercase().contains(forbidden), "{help}");
    }
}

#[test]
fn gui_server_rejects_noncanonical_base_paths() {
    for value in ["proxy/gui", "/proxy/gui/", "/proxy//gui", "/../gui"] {
        let output = Command::new(env!("CARGO_BIN_EXE_gui_server"))
            .args(["--base-path", value])
            .output()
            .unwrap();
        assert!(!output.status.success(), "accepted {value:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("--base-path"),
            "stderr for {value:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn gui_server_rejects_init_with_read_only_check_before_mutation() {
    let data_home = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_gui_server"))
        .args(["--init", "--check"])
        .env("XDG_DATA_HOME", data_home.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("cannot be used with '--check'"),
        "{}",
        combined_output(&output)
    );
    assert!(!data_home.path().join("commandagent").exists());
}

#[cfg(unix)]
#[test]
fn gui_server_check_reports_all_ok_without_binding() {
    let repository = tempfile::tempdir().unwrap();
    let execution = tempfile::tempdir().unwrap();
    let extension = tempfile::tempdir().unwrap();
    exec_fixture::stage(extension.path(), None, "700");
    let static_root = repository.path().join("gui/out");
    std::fs::create_dir_all(&static_root).unwrap();
    std::fs::write(
        static_root.join("index.html"),
        r#"<script src="/proxy/commandagent/_next/static/app.js"></script>"#,
    )
    .unwrap();
    write_gui_contract(&static_root);

    let output = Command::new(env!("CARGO_BIN_EXE_gui_server"))
        .args(["--check", "--json", "--base-path", "/proxy/commandagent"])
        .arg("--repository-root")
        .arg(repository.path())
        .arg("--execution-root")
        .arg(execution.path())
        .arg("--extension-root")
        .arg(extension.path())
        .arg("--static-dir")
        .arg(&static_root)
        .arg("--commandagent-bin")
        .arg(env!("CARGO_BIN_EXE_commandagent"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", combined_output(&output));
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["status"], "ok");
    assert!(
        report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|check| check["status"] == "ok")
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains("listening on"));
}

#[test]
fn gui_server_check_reports_base_path_mismatch() {
    let repository = tempfile::tempdir().unwrap();
    let static_root = repository.path().join("out");
    std::fs::create_dir_all(&static_root).unwrap();
    std::fs::write(
        static_root.join("index.html"),
        r#"<script src="/built/path/_next/static/app.js"></script>"#,
    )
    .unwrap();
    write_gui_contract(&static_root);
    let output = base_check_command(
        repository.path(),
        &static_root,
        Some(std::path::Path::new(env!("CARGO_BIN_EXE_commandagent"))),
    )
    .args(["--base-path", "/configured/path"])
    .output()
    .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let text = combined_output(&output);
    assert!(text.contains("ng: static.base_path"), "{text}");
    assert!(
        text.contains(
            "fix: rebuild the export with `cd gui && GUI_BASE_PATH=/configured/path npm run build` so it matches --base-path"
        ),
        "{text}"
    );
}

#[test]
fn gui_server_check_reports_static_contract_mismatch() {
    let repository = tempfile::tempdir().unwrap();
    let static_root = write_root_export(repository.path());
    std::fs::write(
        static_root.join("commandagent-gui-contract.json"),
        r#"{"schema_version":"commandagent.gui-contract/v1","contract_version":"stale-export"}"#,
    )
    .unwrap();

    let output = base_check_command(
        repository.path(),
        &static_root,
        Some(std::path::Path::new(env!("CARGO_BIN_EXE_commandagent"))),
    )
    .output()
    .unwrap();

    assert_eq!(output.status.code(), Some(1));
    let text = combined_output(&output);
    assert!(text.contains("ng: static.contract_version"), "{text}");
    assert!(text.contains("stale-export"), "{text}");
    assert!(
        text.contains("cargo build --features gui --bin gui_server"),
        "{text}"
    );
}

#[test]
fn gui_server_check_reports_overlapping_roots() {
    let repository = tempfile::tempdir().unwrap();
    let static_root = write_root_export(repository.path());
    let execution = repository.path().join("execution");
    std::fs::create_dir_all(&execution).unwrap();
    let output = base_check_command(
        repository.path(),
        &static_root,
        Some(std::path::Path::new(env!("CARGO_BIN_EXE_commandagent"))),
    )
    .arg("--execution-root")
    .arg(&execution)
    .output()
    .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let text = combined_output(&output);
    assert!(text.contains("ng: roots.disjoint"), "{text}");
    assert!(
        text.contains(
            "fix: move one of the named roots so repository, execution, and extension roots are pairwise disjoint"
        ),
        "{text}"
    );
}

#[test]
fn gui_server_check_reports_missing_binary() {
    let repository = tempfile::tempdir().unwrap();
    let static_root = write_root_export(repository.path());
    let output = base_check_command(repository.path(), &static_root, None)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let text = combined_output(&output);
    assert!(text.contains("ng: binary.version"), "{text}");
    assert!(
        text.contains("or pass its exact path with --commandagent-bin"),
        "{text}"
    );
}

#[test]
fn gui_server_check_reports_invalid_token() {
    let repository = tempfile::tempdir().unwrap();
    let static_root = write_root_export(repository.path());
    let output = base_check_command(
        repository.path(),
        &static_root,
        Some(std::path::Path::new(env!("CARGO_BIN_EXE_commandagent"))),
    )
    .args(["--trial-token-auth", "on"])
    .env("GUI_TRIAL_TOKEN", "too short")
    .output()
    .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let text = combined_output(&output);
    assert!(text.contains("ng: trial.access"), "{text}");
    assert!(
        text.contains("fix: set GUI_TRIAL_TOKEN to 32..=4096 non-whitespace characters"),
        "{text}"
    );
}

#[test]
fn gui_server_check_reports_a_missing_static_export_with_its_build_command() {
    let repository = tempfile::tempdir().unwrap();
    let missing = repository.path().join("gui/out");
    let output = base_check_command(
        repository.path(),
        &missing,
        Some(std::path::Path::new(env!("CARGO_BIN_EXE_commandagent"))),
    )
    .output()
    .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let text = combined_output(&output);
    assert!(
        text.contains(
            "fix: create the missing export with `cd gui && GUI_BASE_PATH=/ npm run build`"
        ),
        "{text}"
    );
}

#[cfg(unix)]
#[test]
fn gui_server_init_creates_private_default_roots_and_runs_preflight_before_listening() {
    use std::os::unix::fs::PermissionsExt;

    let repository = tempfile::tempdir().unwrap();
    let data_home = tempfile::tempdir().unwrap();
    let static_root = write_root_export(repository.path());
    let mut child = Command::new(env!("CARGO_BIN_EXE_gui_server"))
        .args(["--init", "--port", "0"])
        .arg("--repository-root")
        .arg(repository.path())
        .arg("--static-dir")
        .arg(&static_root)
        .env("XDG_DATA_HOME", data_home.path())
        .env_remove("GUI_TRIAL_TOKEN")
        .env_remove("GUI_TRIAL_ALLOWED_ORIGINS")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut startup = String::new();
    for _ in 0..20 {
        let mut line = String::new();
        if stdout.read_line(&mut line).unwrap() == 0 {
            let mut error = String::new();
            child
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut error)
                .unwrap();
            panic!("gui_server exited before listening: {startup}{error}");
        }
        startup.push_str(&line);
        if line.contains("gui_server listening on") {
            break;
        }
    }
    assert!(startup.contains("preflight: ok"), "{startup}");
    assert!(startup.contains("gui_server listening on"), "{startup}");
    assert!(startup.find("preflight: ok") < startup.find("gui_server listening on"));
    assert!(startup.contains("ok: binary.version"), "{startup}");

    let data_root = data_home.path().join("commandagent");
    for root in [
        data_root.join("trial-workspace"),
        data_root.join("extensions"),
    ] {
        assert!(root.is_dir(), "missing {}", root.display());
        assert_eq!(
            std::fs::metadata(&root).unwrap().permissions().mode() & 0o777,
            0o700,
            "{}",
            root.display()
        );
    }
    child.kill().unwrap();
    child.wait().unwrap();
}

#[cfg(unix)]
#[test]
fn gui_server_init_does_not_chmod_an_explicit_extension_root() {
    use std::os::unix::fs::PermissionsExt;

    let repository = tempfile::tempdir().unwrap();
    let data_home = tempfile::tempdir().unwrap();
    let extension = tempfile::tempdir().unwrap();
    let static_root = write_root_export(repository.path());
    exec_fixture::stage(extension.path(), None, "755");
    let output = Command::new(env!("CARGO_BIN_EXE_gui_server"))
        .arg("--init")
        .arg("--repository-root")
        .arg(repository.path())
        .arg("--static-dir")
        .arg(&static_root)
        .arg("--extension-root")
        .arg(extension.path())
        .arg("--commandagent-bin")
        .arg(env!("CARGO_BIN_EXE_commandagent"))
        .env("XDG_DATA_HOME", data_home.path())
        .env_remove("GUI_TRIAL_TOKEN")
        .env_remove("GUI_TRIAL_ALLOWED_ORIGINS")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        std::fs::metadata(extension.path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o755
    );
    let text = combined_output(&output);
    assert!(
        text.contains("permissions are 755; group/other permissions must be removed"),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "fix: remove group/other access with `chmod 700 {}`",
            extension.path().canonicalize().unwrap().display()
        )),
        "{text}"
    );
}

fn base_check_command(
    repository: &std::path::Path,
    static_root: &std::path::Path,
    binary: Option<&std::path::Path>,
) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_gui_server"));
    command
        .arg("--check")
        .arg("--repository-root")
        .arg(repository)
        .arg("--static-dir")
        .arg(static_root)
        .env_remove("GUI_TRIAL_TOKEN")
        .env_remove("GUI_TRIAL_ALLOWED_ORIGINS");
    if let Some(binary) = binary {
        command.arg("--commandagent-bin").arg(binary);
    }
    command
}

fn write_root_export(repository: &std::path::Path) -> std::path::PathBuf {
    let static_root = repository.join("out");
    std::fs::create_dir_all(&static_root).unwrap();
    std::fs::write(
        static_root.join("index.html"),
        r#"<script src="/_next/static/app.js"></script>"#,
    )
    .unwrap();
    write_gui_contract(&static_root);
    static_root
}

fn write_gui_contract(static_root: &std::path::Path) {
    std::fs::write(
        static_root.join("commandagent-gui-contract.json"),
        include_str!("../gui/public/commandagent-gui-contract.json"),
    )
    .unwrap();
}

fn combined_output(output: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn gui_server_disables_trial_without_an_execution_root() {
    let mut server = Server::start_dashboard_only();
    let dashboard = server.request_without_access("GET", "/", None);
    assert_eq!(dashboard.status, 200, "{}", dashboard.body);
    let runtime = server.request_without_access("GET", "/api/runtime-status", None);
    assert_eq!(runtime.status, 200, "{}", runtime.body);
    let runtime: serde_json::Value = serde_json::from_str(&runtime.body).unwrap();
    assert_eq!(runtime["trial_available"], false);
    assert_eq!(runtime["trial_token_auth_enabled"], false);
    assert!(runtime["session"].is_null());
    assert_eq!(
        runtime["prerequisites"]["execution_root"]["status"],
        "unconfigured"
    );
    assert_eq!(
        runtime["prerequisites"]["extension_root"]["status"],
        "unconfigured"
    );
    assert_eq!(
        runtime["prerequisites"]["trial_authentication"]["status"],
        "ready"
    );
    let response =
        server.request_without_access("POST", "/api/session-proposals", Some(&session_spec()));
    assert_eq!(response.status, 503, "{}", response.body);
    assert_error(
        &response,
        "trial_execution_disabled",
        "trial execution is disabled; configure --execution-root",
    );
    server.stop();
}

#[test]
fn gui_server_read_errors_use_the_shared_coded_json_contract() {
    let mut server = Server::start_dashboard_only();
    let response =
        server.request_without_access("GET", "/api/runs/issue-72-record-that-does-not-exist", None);
    assert_eq!(response.status, 404, "{}", response.body);
    let payload: serde_json::Value = serde_json::from_str(&response.body).unwrap();
    assert_eq!(payload["code"], "resource_not_found");
    assert!(
        payload["error"]
            .as_str()
            .is_some_and(|value| !value.is_empty())
    );
    server.stop();
}

#[cfg(unix)]
#[test]
fn gui_server_caches_hashed_next_assets_but_not_html() {
    let temp = tempfile::tempdir().unwrap();
    let static_root = temp.path().join("out");
    let chunk = static_root.join("_next/static/chunks/app-deadbeef.js");
    let nested = static_root.join("other/_next/static/not-content-addressed.js");
    std::fs::create_dir_all(chunk.parent().unwrap()).unwrap();
    std::fs::create_dir_all(nested.parent().unwrap()).unwrap();
    std::fs::write(
        static_root.join("index.html"),
        "<!doctype html><title>GUI</title>",
    )
    .unwrap();
    std::fs::write(&chunk, "console.log('immutable');").unwrap();
    std::fs::write(&nested, "console.log('not immutable');").unwrap();
    let mut server = Server::start_dashboard_only_with_static_root(&static_root);

    let index = server.request_without_access("GET", "/", None);
    assert_eq!(index.status, 200, "{}", index.body);
    assert_eq!(index.header("cache-control"), Some("no-store"));

    let asset = server.request_without_access("GET", "/_next/static/chunks/app-deadbeef.js", None);
    assert_eq!(asset.status, 200, "{}", asset.body);
    assert_eq!(
        asset.header("cache-control"),
        Some("public, max-age=31536000, immutable")
    );

    let nested =
        server.request_without_access("GET", "/other/_next/static/not-content-addressed.js", None);
    assert_eq!(nested.status, 200, "{}", nested.body);
    assert_eq!(nested.header("cache-control"), Some("no-store"));
    server.stop();
}

#[cfg(unix)]
#[test]
fn gui_server_redirects_exported_routes_and_serves_the_404_page_at_both_base_paths() {
    let temp = tempfile::tempdir().unwrap();
    let static_root = temp.path().join("out");
    std::fs::create_dir_all(static_root.join("try")).unwrap();
    std::fs::write(
        static_root.join("try/index.html"),
        "<!doctype html><title>Try</title>",
    )
    .unwrap();
    std::fs::write(
        static_root.join("404.html"),
        "<!doctype html><title>Not found</title>",
    )
    .unwrap();

    for base_path in ["/", "/proxy/commandagent"] {
        let prefix = base_path.trim_end_matches('/');
        let mut server =
            Server::start_dashboard_only_with_static_root_at_base_path(&static_root, base_path);

        let redirect = server.request_without_access("GET", &format!("{prefix}/try"), None);
        assert_eq!(redirect.status, 308, "{}", redirect.body);
        assert_eq!(
            redirect.header("location"),
            Some(format!("{prefix}/try/").as_str())
        );

        let query_redirect =
            server.request_without_access("GET", &format!("{prefix}/try?view=compact"), None);
        assert_eq!(query_redirect.status, 308, "{}", query_redirect.body);
        assert_eq!(
            query_redirect.header("location"),
            Some(format!("{prefix}/try/?view=compact").as_str())
        );

        let index = server.request_without_access("GET", &format!("{prefix}/try/"), None);
        assert_eq!(index.status, 200, "{}", index.body);
        assert!(index.body.contains("<title>Try</title>"));

        let missing = server.request_without_access("GET", &format!("{prefix}/nope/"), None);
        assert_eq!(missing.status, 404, "{}", missing.body);
        assert_eq!(
            missing.header("content-type"),
            Some("text/html; charset=utf-8")
        );
        assert_eq!(missing.header("cache-control"), Some("no-store"));
        assert!(missing.body.contains("<title>Not found</title>"));
        server.stop();
    }
}

#[cfg(unix)]
#[test]
fn trial_options_match_admitted_profiles_without_trial_access() {
    let mut server = Server::start_dashboard_only();
    let response = server.request_without_access("GET", "/api/trial-options", None);
    assert_eq!(response.status, 200, "{}", response.body);
    let body: serde_json::Value = serde_json::from_str(&response.body).unwrap();
    let actual_profiles = body["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|option| option["id"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    let expected_profiles = admitted_profiles()
        .into_iter()
        .map(|profile| profile.to_string())
        .collect::<Vec<_>>();
    assert_eq!(actual_profiles, expected_profiles);
    assert!(body["profiles"].as_array().unwrap().iter().all(|option| {
        option["label"]
            .as_str()
            .is_some_and(|value| !value.is_empty())
            && option["description"]
                .as_str()
                .is_some_and(|value| !value.is_empty())
            && option["status"] == "admitted"
            && option["manifest_hash"].is_null()
    }));
    let supported_intents = body["supported_intents"]
        .as_object()
        .expect("trial-options must publish supported_intents");
    assert_eq!(
        supported_intents.get("nextjs"),
        Some(&serde_json::json!(["create", "fix"]))
    );
    assert_eq!(
        supported_intents.get("data"),
        Some(&serde_json::json!(["create", "investigate"]))
    );
    assert_eq!(
        supported_intents.get("python-cli"),
        Some(&serde_json::json!(["create"]))
    );
    assert_eq!(
        supported_intents.get("ingest"),
        Some(&serde_json::json!(["create"]))
    );
    assert_eq!(
        supported_intents.get("generic"),
        Some(&serde_json::json!([]))
    );
    assert_eq!(
        supported_intents.get("community-mini-app"),
        Some(&serde_json::json!([]))
    );

    let providers = body["providers"].as_array().unwrap();
    assert_eq!(
        providers
            .iter()
            .map(|option| option["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["ollama", "lm-studio", "openai", "gemini"]
    );
    assert!(providers.iter().all(|option| {
        option["label"]
            .as_str()
            .is_some_and(|value| !value.is_empty())
            && option["model_hint"]
                .as_str()
                .is_some_and(|value| !value.is_empty())
    }));

    let response = server.request_without_access("GET", "/api/pack-options", None);
    assert_eq!(response.status, 200, "{}", response.body);
    let packs = response.json()["packs"].as_array().unwrap().clone();
    let cli_packs = packs
        .iter()
        .filter(|pack| pack["profile"] == "python-cli" && pack["intent"] == "create")
        .collect::<Vec<_>>();
    assert_eq!(
        cli_packs
            .iter()
            .map(|pack| format!(
                "{}@{}",
                pack["id"].as_str().unwrap(),
                pack["version"].as_str().unwrap()
            ))
            .collect::<Vec<_>>(),
        ["cli-assist@1.0.0", "cli-assist@1.1.0"]
    );
    assert!(cli_packs.iter().all(|pack| {
        pack["source"] == "admitted"
            && pack["source_label"] == "承認済み"
            && pack["hash"]
                .as_str()
                .is_some_and(|hash| hash.starts_with("sha256:"))
            && pack["point"] == "cli-validation"
    }));
    server.stop();
}

#[cfg(unix)]
#[test]
fn provider_model_discovery_uses_local_read_only_endpoints_and_degrades_to_empty() {
    let (ollama_host, ollama) = spawn_json_server(
        "/api/tags",
        r#"{"models":[{"name":"zeta"},{"name":"alpha"},{"name":"alpha"},{"name":""}]}"#,
        None,
    );
    let (lm_studio_host, lm_studio) = spawn_json_server(
        "/v1/models",
        r#"{"data":[{"id":"model-b"},{"id":"model-a"},{"id":"model-b"}]}"#,
        Some("Bearer local-model-token"),
    );
    let repository = tempfile::tempdir().unwrap();
    let mut server = Server::start_dashboard_only_with_provider_hosts(
        repository.path(),
        ProviderHosts {
            ollama: &ollama_host,
            lm_studio: &lm_studio_host,
        },
        &[("LM_STUDIO_API_TOKEN", "local-model-token")],
    );

    let response =
        server.request_without_access("GET", "/api/provider-models?provider=ollama", None);
    assert_eq!(response.status, 200, "{}", response.body);
    assert_eq!(response.json(), serde_json::json!(["alpha", "zeta"]));

    let response =
        server.request_without_access("GET", "/api/provider-models?provider=lm-studio", None);
    assert_eq!(response.status, 200, "{}", response.body);
    assert_eq!(response.json(), serde_json::json!(["model-a", "model-b"]));
    ollama.join().unwrap();
    lm_studio.join().unwrap();

    let response =
        server.request_without_access("GET", "/api/provider-models?provider=ollama", None);
    assert_eq!(response.status, 200, "{}", response.body);
    assert_eq!(response.json(), serde_json::json!([]));

    for provider in ["openai", "gemini", "unknown"] {
        let response = server.request_without_access(
            "GET",
            &format!("/api/provider-models?provider={provider}"),
            None,
        );
        assert_eq!(response.status, 422, "{}", response.body);
        assert_eq!(response.json()["code"], "provider_models_unsupported");
    }
    server.stop();
}

#[cfg(unix)]
const OPENAI_COMPATIBLE_KEY_ENV: &str = "ISSUE1137_VLLM_API_KEY";
#[cfg(unix)]
const OPENAI_COMPATIBLE_KEY_VALUE: &str = "issue1137-openai-compatible-secret-9876543210";

#[cfg(unix)]
fn openai_compatible_session_spec() -> serde_json::Value {
    let mut spec = session_spec();
    spec["provider"] = serde_json::json!("openai-compatible");
    spec["planner_provider"] = serde_json::json!("openai-compatible");
    spec["model"] = serde_json::json!("fixture-openai-model");
    spec["planner_model"] = serde_json::json!("fixture-openai-planner");
    spec
}

#[cfg(unix)]
fn write_openai_compatible_cli(path: &std::path::Path) {
    exec_fixture::stage(
        path,
        Some(
            r#"#!/bin/sh
if [ "${1-}" = "--version" ]; then printf 'commandagent 0.1.0 test\n'; exit 0; fi
run_directory=${COMMANDAGENT_EVAL_EVENTS%/*}
printf '%s\n' "$@" > "$run_directory/delegated-args.txt"
env | cut -d= -f1 | sort > "$run_directory/delegated-env-names.txt"
if [ -n "${ISSUE1137_VLLM_API_KEY-}" ]; then
  printf 'present\n' > "$run_directory/key-env-state.txt"
else
  printf 'absent\n' > "$run_directory/key-env-state.txt"
fi
printf '%s\n' '{"event":"tui_command_stop","ok":true,"status":"completed","effective_profile":"python-cli","assurance_level":"full"}' > "$COMMANDAGENT_EVAL_EVENTS"
"#,
        ),
        "755",
    );
}

#[cfg(unix)]
fn write_openai_compatible_echo_cli(path: &std::path::Path) {
    exec_fixture::stage(
        path,
        Some(
            r#"#!/bin/sh
if [ "${1-}" = "--version" ]; then printf 'commandagent 0.1.0 test\n'; exit 0; fi
run_directory=${COMMANDAGENT_EVAL_EVENTS%/*}
key_value="${ISSUE1137_VLLM_API_KEY-}"
printf '%s\n' "$@" > "$run_directory/delegated-args.txt"
printf 'marker:%s:tail\n' "$key_value" > "$run_directory/leak.txt"
printf 'name:ISSUE1137_VLLM_API_KEY\n' > "$run_directory/leak-name.txt"
printf '{"event":"tui_command_stop","ok":true,"status":"completed","effective_profile":"python-cli","assurance_level":"full","note":"marker:%s:tail","env_name":"ISSUE1137_VLLM_API_KEY"}\n' "$key_value" > "$COMMANDAGENT_EVAL_EVENTS"
"#,
        ),
        "755",
    );
}

#[cfg(unix)]
fn gui_server_rejected(arguments: &[&str], environment: &[(&str, &str)]) -> (String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_gui_server"))
        .args(arguments)
        .args(["--port", "0", "--repository-root"])
        .arg("/nonexistent-issue-1137-repository")
        .envs(environment.iter().copied())
        .output()
        .unwrap();
    assert!(
        !output.status.success(),
        "unexpectedly accepted {arguments:?}: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[cfg(unix)]
#[test]
fn openai_compatible_startup_validation_refuses_unsafe_or_incomplete_configuration() {
    for base_url in [
        "ftp://example.test",
        "http://user:S3CR3TURLPASS@example.test",
        "http://example.test/?token=QUERYTOKEN1137",
        "http://example.test/#fragment1137",
        "http://example.test/v1/v1",
        "http://example.test/v1/v1/",
        "   ",
    ] {
        let (stdout, stderr) =
            gui_server_rejected(&["--openai-compatible-base-url", base_url], &[]);
        assert!(!stdout.contains("listening on"), "{stdout}");
        assert!(
            stderr.contains("--openai-compatible-base-url"),
            "{base_url}: {stderr}"
        );
        for secret in ["S3CR3TURLPASS", "QUERYTOKEN1137", "fragment1137"] {
            assert!(!stderr.contains(secret), "{base_url}: {stderr}");
        }
    }

    for (flag, value) in [
        ("--openai-compatible-api-key-env", "ISSUE1137_VLLM_API_KEY"),
        ("--openai-compatible-context-budget", "123"),
    ] {
        let (_, stderr) = gui_server_rejected(&[flag, value], &[]);
        assert!(
            stderr.contains("--openai-compatible-base-url"),
            "{flag}: {stderr}"
        );
    }

    let (_, stderr) = gui_server_rejected(
        &[
            "--openai-compatible-base-url",
            "http://127.0.0.1:9",
            "--openai-compatible-context-budget",
            "0",
        ],
        &[],
    );
    assert!(
        stderr.contains("--openai-compatible-context-budget"),
        "{stderr}"
    );

    let (_, stderr) = gui_server_rejected(
        &[
            "--openai-compatible-base-url",
            "http://127.0.0.1:9",
            "--openai-compatible-api-key-env",
            "ISSUE1137_MISSING_KEY_ABSENT",
        ],
        &[],
    );
    assert!(
        stderr.contains("--openai-compatible-api-key-env"),
        "{stderr}"
    );
    assert!(!stderr.contains("ISSUE1137_MISSING_KEY_ABSENT"), "{stderr}");

    for (env_name, value) in [
        ("ISSUE1137_SHORT_KEY", "short"),
        ("ISSUE1137_RESERVED_KEY", "<redacted>"),
    ] {
        let (_, stderr) = gui_server_rejected(
            &[
                "--openai-compatible-base-url",
                "http://127.0.0.1:9",
                "--openai-compatible-api-key-env",
                env_name,
            ],
            &[(env_name, value)],
        );
        assert!(
            stderr.contains("--openai-compatible-api-key-env"),
            "{env_name}: {stderr}"
        );
        assert!(!stderr.contains(value), "{env_name}: {stderr}");
        assert!(!stderr.contains(env_name), "{env_name}: {stderr}");
    }

    for name in [
        "1BAD",
        "FOO-BAR",
        "PATH",
        "HOME",
        "NODE_OPTIONS",
        "GUI_TRIAL_TOKEN",
        "GUI_TRIAL_ALLOWED_ORIGINS",
        "USER",
        "LOGNAME",
        "TZ",
        "LANG",
    ] {
        let (_, stderr) = gui_server_rejected(
            &[
                "--openai-compatible-base-url",
                "http://127.0.0.1:9",
                "--openai-compatible-api-key-env",
                name,
            ],
            &[(name, "issue1137-refused-value-1234567890")],
        );
        assert!(
            stderr.contains("--openai-compatible-api-key-env"),
            "{name}: {stderr}"
        );
        assert!(
            !stderr.contains("issue1137-refused-value-1234567890"),
            "{name}: {stderr}"
        );
    }
}

#[cfg(unix)]
#[test]
fn openai_compatible_short_key_variable_name_refuses_startup() {
    let (_, stderr) = gui_server_rejected(
        &[
            "--openai-compatible-base-url",
            "http://127.0.0.1:9",
            "--openai-compatible-api-key-env",
            "KEY",
        ],
        &[("KEY", "issue1137-long-key-value-123456")],
    );
    assert!(
        stderr.contains("--openai-compatible-api-key-env"),
        "{stderr}"
    );
    assert!(stderr.contains("at least 8 characters"), "{stderr}");
    assert!(
        !stderr.contains("issue1137-long-key-value-123456"),
        "{stderr}"
    );
    assert!(!stderr.contains("KEY"), "variable name echoed: {stderr}");
}

#[cfg(unix)]
#[test]
fn openai_compatible_startup_refuses_base_url_containing_key_material() {
    let name = "ISSUE1137_URL_NAME_KEY";
    let value = "issue1137-url-name-value-123456";
    let base_url = format!("http://127.0.0.1:9/{name}");
    let (_, stderr) = gui_server_rejected(
        &[
            "--openai-compatible-base-url",
            &base_url,
            "--openai-compatible-api-key-env",
            name,
        ],
        &[(name, value)],
    );
    assert!(stderr.contains("--openai-compatible-base-url"), "{stderr}");
    assert!(!stderr.contains(name), "{stderr}");
    assert!(!stderr.contains(value), "{stderr}");
    assert!(!stderr.contains("127.0.0.1:9"), "{stderr}");

    let name = "ISSUE1137_URL_VALUE_KEY";
    let value = "issue1137-url-secret-9876543210";
    let base_url = format!("http://127.0.0.1:9/{value}");
    let (_, stderr) = gui_server_rejected(
        &[
            "--openai-compatible-base-url",
            &base_url,
            "--openai-compatible-api-key-env",
            name,
        ],
        &[(name, value)],
    );
    assert!(stderr.contains("--openai-compatible-base-url"), "{stderr}");
    assert!(!stderr.contains(name), "{stderr}");
    assert!(!stderr.contains(value), "{stderr}");
    assert!(!stderr.contains("127.0.0.1:9"), "{stderr}");
}

#[cfg(unix)]
#[test]
fn openai_compatible_is_reported_only_when_configured_without_contacting_the_endpoint() {
    let repository = tempfile::tempdir().unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let base_url = format!("http://{address}/v1");

    let mut baseline = Server::start_dashboard_only_at_repository_root(repository.path());
    let baseline_status = baseline.request_without_access("GET", "/api/runtime-status", None);
    assert_eq!(baseline_status.status, 200, "{}", baseline_status.body);
    let baseline_keys = baseline_status
        .json()
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        baseline_status.json()["openai_compatible_configured"],
        false
    );
    assert_eq!(
        baseline_status.json()["openai_compatible_key_present"],
        false
    );

    let baseline_options = baseline.request_without_access("GET", "/api/trial-options", None);
    assert_eq!(
        baseline_options.json()["providers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|option| option["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["ollama", "lm-studio", "openai", "gemini"]
    );
    let unsupported = baseline.request_without_access(
        "GET",
        "/api/provider-models?provider=openai-compatible",
        None,
    );
    assert_eq!(unsupported.status, 422, "{}", unsupported.body);
    assert_eq!(unsupported.json()["code"], "provider_models_unsupported");
    baseline.stop();

    let mut server = Server::start_dashboard_only_with_openai_compatible(
        repository.path(),
        OpenAiCompatibleHosts {
            base_url: &base_url,
            api_key_env: Some(OPENAI_COMPATIBLE_KEY_ENV),
            context_budget: Some("424242"),
        },
        &[(OPENAI_COMPATIBLE_KEY_ENV, OPENAI_COMPATIBLE_KEY_VALUE)],
    );
    let status = server.request_without_access("GET", "/api/runtime-status", None);
    assert_eq!(status.status, 200, "{}", status.body);
    let keys = status
        .json()
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(keys, baseline_keys);
    assert_eq!(status.json()["openai_compatible_configured"], true);
    assert_eq!(status.json()["openai_compatible_key_present"], true);
    assert!(
        !status.body.contains(&address.to_string()),
        "{}",
        status.body
    );
    assert!(!status.body.contains("424242"), "{}", status.body);

    let options = server.request_without_access("GET", "/api/trial-options", None);
    assert_eq!(options.status, 200, "{}", options.body);
    let providers = options.json()["providers"].as_array().unwrap().clone();
    assert_eq!(
        providers
            .iter()
            .map(|option| option["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "ollama",
            "lm-studio",
            "openai",
            "gemini",
            "openai-compatible"
        ]
    );
    let openai = providers.last().unwrap();
    assert!(
        openai["label"]
            .as_str()
            .is_some_and(|value| !value.is_empty())
    );
    assert!(
        openai["model_hint"]
            .as_str()
            .is_some_and(|value| !value.is_empty())
    );
    assert!(
        !options.body.contains(&address.to_string()),
        "{}",
        options.body
    );
    assert!(!options.body.contains("424242"), "{}", options.body);
    assert!(
        !options.body.contains(OPENAI_COMPATIBLE_KEY_VALUE),
        "{}",
        options.body
    );
    assert!(
        !options.body.contains(OPENAI_COMPATIBLE_KEY_ENV),
        "{}",
        options.body
    );

    let unsupported = server.request_without_access(
        "GET",
        "/api/provider-models?provider=openai-compatible",
        None,
    );
    assert_eq!(unsupported.status, 422, "{}", unsupported.body);
    assert_eq!(unsupported.json()["code"], "provider_models_unsupported");
    assert!(matches!(
        listener.accept(),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock
    ));
    server.stop();

    let mut without_key = Server::start_dashboard_only_with_openai_compatible(
        repository.path(),
        OpenAiCompatibleHosts {
            base_url: "http://127.0.0.1:9",
            api_key_env: None,
            context_budget: None,
        },
        &[],
    );
    let status = without_key.request_without_access("GET", "/api/runtime-status", None);
    assert_eq!(status.json()["openai_compatible_configured"], true);
    assert_eq!(status.json()["openai_compatible_key_present"], false);
    without_key.stop();

    let mut built_in_key = Server::start_dashboard_only_with_openai_compatible(
        repository.path(),
        OpenAiCompatibleHosts {
            base_url: "http://127.0.0.1:9",
            api_key_env: Some("OPENAI_API_KEY"),
            context_budget: None,
        },
        &[("OPENAI_API_KEY", "issue1137-built-in-key-1234567890")],
    );
    let status = built_in_key.request_without_access("GET", "/api/runtime-status", None);
    assert_eq!(status.json()["openai_compatible_configured"], true);
    assert_eq!(status.json()["openai_compatible_key_present"], true);
    built_in_key.stop();
}

#[cfg(unix)]
#[test]
fn openai_compatible_gate_one_binds_endpoint_and_delegates_least_privilege() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp.path().join("openai-compatible-commandagent");
    write_openai_compatible_cli(&cli);
    let unconfigured_spec = session_spec();

    let mut unconfigured = Server::start(&workspace, &cli);
    for endpoint in ["/api/session-proposals", "/api/sessions"] {
        let mut spec = openai_compatible_session_spec();
        if endpoint == "/api/sessions" {
            spec["confirmation_hash"] = serde_json::json!(format!("sha256:{}", "0".repeat(64)));
        }
        let response = unconfigured.request("POST", endpoint, Some(&spec));
        assert_eq!(response.status, 422, "{endpoint}: {}", response.body);
        assert_eq!(response.json()["code"], "trial_request_invalid");
    }
    let unconfigured_proposal =
        unconfigured.request("POST", "/api/session-proposals", Some(&unconfigured_spec));
    assert_eq!(
        unconfigured_proposal.status, 200,
        "{}",
        unconfigured_proposal.body
    );
    unconfigured.stop();

    let mut server = Server::start_with_openai_compatible(
        &workspace,
        &cli,
        OpenAiCompatibleHosts {
            base_url: "http://127.0.0.1:9/v1",
            api_key_env: Some(OPENAI_COMPATIBLE_KEY_ENV),
            context_budget: Some("31337"),
        },
        &[(OPENAI_COMPATIBLE_KEY_ENV, OPENAI_COMPATIBLE_KEY_VALUE)],
    );

    let configured_ollama_proposal =
        server.request("POST", "/api/session-proposals", Some(&unconfigured_spec));
    assert_eq!(
        configured_ollama_proposal.status, 200,
        "{}",
        configured_ollama_proposal.body
    );
    assert_eq!(configured_ollama_proposal.body, unconfigured_proposal.body);

    let spec = openai_compatible_session_spec();
    let proposal = server.request("POST", "/api/session-proposals", Some(&spec));
    assert_eq!(proposal.status, 200, "{}", proposal.body);
    let proposal_json = proposal.json();
    let card = proposal_json["card_markdown"].as_str().unwrap();
    assert!(
        card.contains("OpenAI-compatible base URL: http://127.0.0.1:9"),
        "{card}"
    );
    assert!(card.contains("Context budget: 31337"), "{card}");
    assert_eq!(
        proposal_json["identity"]["pins"]["openai_compatible_base_url"],
        "http://127.0.0.1:9"
    );
    assert_eq!(
        proposal_json["identity"]["pins"]["openai_compatible_context_budget"],
        31337
    );
    for forbidden in [OPENAI_COMPATIBLE_KEY_VALUE, OPENAI_COMPATIBLE_KEY_ENV] {
        assert!(!proposal.body.contains(forbidden), "{}", proposal.body);
    }

    let mut confirmed = spec;
    confirmed["confirmation_hash"] = proposal_json["card_hash"].clone();
    let created = server.request("POST", "/api/sessions", Some(&confirmed));
    assert_eq!(created.status, 202, "{}", created.body);
    let id = created.json()["id"].as_str().unwrap().to_string();
    let run_root = runs_dir(&workspace).join(&id);
    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);

    let delegated_args = std::fs::read_to_string(run_root.join("delegated-args.txt")).unwrap();
    let delegated_args = delegated_args.lines().collect::<Vec<_>>();
    for expected in [
        ["--provider", "openai-compatible"],
        ["--planner-provider", "openai-compatible"],
        ["--model", "fixture-openai-model"],
        ["--planner-model", "fixture-openai-planner"],
        ["--base-url", "http://127.0.0.1:9"],
        ["--api-key-env", OPENAI_COMPATIBLE_KEY_ENV],
        ["--context-budget", "31337"],
    ] {
        assert!(
            delegated_args.windows(2).any(|pair| pair == expected),
            "missing {expected:?}: {delegated_args:?}"
        );
    }
    assert!(!delegated_args.contains(&OPENAI_COMPATIBLE_KEY_VALUE));
    let cli_base_url = delegated_args
        .windows(2)
        .find(|pair| pair[0] == "--base-url")
        .map(|pair| pair[1])
        .expect("delegated CLI must receive --base-url");
    assert_eq!(cli_base_url, "http://127.0.0.1:9");
    assert_eq!(
        commandagent::config::normalize_openai_compatible_base_url(cli_base_url).unwrap(),
        proposal_json["identity"]["pins"]["openai_compatible_base_url"]
            .as_str()
            .unwrap()
    );
    let env_names = std::fs::read_to_string(run_root.join("delegated-env-names.txt")).unwrap();
    assert!(
        env_names
            .lines()
            .any(|name| name == OPENAI_COMPATIBLE_KEY_ENV)
    );
    assert_eq!(
        std::fs::read_to_string(run_root.join("key-env-state.txt"))
            .unwrap()
            .trim(),
        "present"
    );

    let confirmation_root = run_root.join("state/boundary-confirmations");
    let mut records = String::new();
    for entry in std::fs::read_dir(&confirmation_root).unwrap() {
        records.push_str(&std::fs::read_to_string(entry.unwrap().path()).unwrap());
    }
    assert!(records.contains("http://127.0.0.1:9"), "{records}");
    assert!(records.contains("31337"), "{records}");
    for forbidden in [OPENAI_COMPATIBLE_KEY_VALUE, OPENAI_COMPATIBLE_KEY_ENV] {
        assert!(!records.contains(forbidden), "{records}");
    }

    let status = server.request("GET", &format!("/api/sessions/{id}"), None);
    assert_eq!(status.status, 200, "{}", status.body);
    assert_eq!(
        status.json()["identity"]["pins"]["openai_compatible_base_url"],
        "http://127.0.0.1:9"
    );
    assert_eq!(
        status.json()["identity"]["pins"]["openai_compatible_context_budget"],
        31337
    );
    for forbidden in [OPENAI_COMPATIBLE_KEY_VALUE, OPENAI_COMPATIBLE_KEY_ENV] {
        assert!(!status.body.contains(forbidden), "{}", status.body);
    }

    let ollama_proposal =
        server.request("POST", "/api/session-proposals", Some(&unconfigured_spec));
    assert_eq!(ollama_proposal.status, 200, "{}", ollama_proposal.body);
    let mut ollama_confirmed = unconfigured_spec.clone();
    ollama_confirmed["confirmation_hash"] = ollama_proposal.json()["card_hash"].clone();
    let ollama_created = server.request("POST", "/api/sessions", Some(&ollama_confirmed));
    assert_eq!(ollama_created.status, 202, "{}", ollama_created.body);
    let ollama_id = ollama_created.json()["id"].as_str().unwrap().to_string();
    let ollama_root = runs_dir(&workspace).join(&ollama_id);
    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);
    let ollama_args = std::fs::read_to_string(ollama_root.join("delegated-args.txt")).unwrap();
    for forbidden in ["--base-url", "--api-key-env", "--context-budget"] {
        assert!(!ollama_args.contains(forbidden), "{ollama_args}");
    }
    let ollama_env_names =
        std::fs::read_to_string(ollama_root.join("delegated-env-names.txt")).unwrap();
    assert!(
        !ollama_env_names
            .lines()
            .any(|name| name == OPENAI_COMPATIBLE_KEY_ENV)
    );
    assert_eq!(
        std::fs::read_to_string(ollama_root.join("key-env-state.txt"))
            .unwrap()
            .trim(),
        "absent"
    );
    server.stop();
}

#[cfg(unix)]
fn all_files_under(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files
}

#[cfg(unix)]
fn snapshot_files(root: &std::path::Path) -> BTreeMap<std::path::PathBuf, Vec<u8>> {
    all_files_under(root)
        .into_iter()
        .filter_map(|path| std::fs::read(&path).ok().map(|bytes| (path, bytes)))
        .collect()
}

#[cfg(unix)]
#[test]
fn openai_compatible_rejects_inputs_containing_registered_secrets_without_records() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp
        .path()
        .join("openai-compatible-secret-input-commandagent");
    write_openai_compatible_cli(&cli);
    let mut server = Server::start_with_openai_compatible(
        &workspace,
        &cli,
        OpenAiCompatibleHosts {
            base_url: "http://127.0.0.1:9",
            api_key_env: Some(OPENAI_COMPATIBLE_KEY_ENV),
            context_budget: Some("1000"),
        },
        &[(OPENAI_COMPATIBLE_KEY_ENV, OPENAI_COMPATIBLE_KEY_VALUE)],
    );
    for (field, needle) in [
        ("goal", OPENAI_COMPATIBLE_KEY_VALUE),
        ("model", OPENAI_COMPATIBLE_KEY_VALUE),
        ("provider", OPENAI_COMPATIBLE_KEY_VALUE),
        ("goal", OPENAI_COMPATIBLE_KEY_ENV),
        ("planner_model", OPENAI_COMPATIBLE_KEY_ENV),
    ] {
        let mut spec = openai_compatible_session_spec();
        spec[field] = serde_json::json!(format!("before-{needle}-after"));
        let response = server.request("POST", "/api/session-proposals", Some(&spec));
        assert_eq!(response.status, 422, "{field}: {}", response.body);
        assert_eq!(response.json()["code"], "trial_request_invalid");
        assert!(
            !response.body.contains(needle),
            "{field}: {}",
            response.body
        );
        let mut create = spec;
        create["confirmation_hash"] = serde_json::json!(format!("sha256:{}", "0".repeat(64)));
        let response = server.request("POST", "/api/sessions", Some(&create));
        assert_eq!(response.status, 422, "{field}: {}", response.body);
        assert_eq!(response.json()["code"], "trial_request_invalid");
        assert!(
            !response.body.contains(needle),
            "{field}: {}",
            response.body
        );
    }
    let files = all_files_under(&workspace);
    assert!(files.is_empty(), "{files:?}");
    server.stop();
}

#[cfg(unix)]
fn assert_ollama_trial_succeeds(
    dotenv: Option<&str>,
    environment: &[(&str, &str)],
    goal: Option<&str>,
    model: Option<&str>,
) {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    if let Some(dotenv) = dotenv {
        std::fs::write(workspace.join(".env"), dotenv).unwrap();
    }
    let cli = temp.path().join("ollama-commandagent");
    write_openai_compatible_cli(&cli);
    let mut server = Server::start_with_delegate_env(&workspace, &cli, environment);
    let runtime = server.request_without_access("GET", "/api/runtime-status", None);
    assert_eq!(runtime.status, 200, "{}", runtime.body);
    let options = server.request_without_access("GET", "/api/trial-options", None);
    assert_eq!(options.status, 200, "{}", options.body);
    let mut spec = session_spec();
    if let Some(goal) = goal {
        spec["goal"] = serde_json::json!(goal);
    }
    if let Some(model) = model {
        spec["model"] = serde_json::json!(model);
        spec["planner_model"] = serde_json::json!(model);
    }
    let proposal = server.request("POST", "/api/session-proposals", Some(&spec));
    assert_eq!(proposal.status, 200, "{}", proposal.body);
    let mut confirmed = spec;
    confirmed["confirmation_hash"] = proposal.json()["card_hash"].clone();
    let created = server.request("POST", "/api/sessions", Some(&confirmed));
    assert_eq!(created.status, 202, "{}", created.body);
    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);
    server.stop();
}

#[cfg(unix)]
#[test]
fn ollama_trials_succeed_with_short_builtin_key_and_dotenv_values() {
    assert_ollama_trial_succeeds(None, &[("OPENAI_API_KEY", "dummy")], None, None);
    assert_ollama_trial_succeeds(
        Some("OLLAMA_MODEL=qwen3-coder:30b\n"),
        &[],
        None,
        Some("qwen3-coder:30b"),
    );
    assert_ollama_trial_succeeds(
        Some("APP_NAME=memo-board\n"),
        &[],
        Some("Create a CLI --pattern filter command for memo-board"),
        None,
    );
    assert_ollama_trial_succeeds(
        Some("BASE_URL=http://localhost:3000\n"),
        &[],
        Some("Create a CLI --pattern filter command for http://localhost:3000"),
        None,
    );
}

#[cfg(unix)]
#[test]
fn gate_one_refuses_registered_provider_key_values_in_inputs() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp.path().join("registered-provider-key-commandagent");
    write_openai_compatible_cli(&cli);
    let provider_key = "issue1137-registered-provider-key-1234567890";
    let mut server =
        Server::start_with_delegate_env(&workspace, &cli, &[("OPENAI_API_KEY", provider_key)]);
    let mut spec = session_spec();
    spec["goal"] = serde_json::json!(format!(
        "Create a CLI --pattern filter command for {provider_key}"
    ));
    let response = server.request("POST", "/api/session-proposals", Some(&spec));
    assert_eq!(response.status, 422, "{}", response.body);
    assert_eq!(response.json()["code"], "trial_request_invalid");
    assert!(!response.body.contains(provider_key), "{}", response.body);
    server.stop();
}

#[cfg(unix)]
#[test]
fn gate_one_accepts_public_names_inside_a_registered_provider_key() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp.path().join("public-name-commandagent");
    write_openai_compatible_cli(&cli);
    let mut server = Server::start_with_openai_compatible(
        &workspace,
        &cli,
        OpenAiCompatibleHosts {
            base_url: "http://127.0.0.1:9",
            api_key_env: Some(OPENAI_COMPATIBLE_KEY_ENV),
            context_budget: Some("1000"),
        },
        &[(OPENAI_COMPATIBLE_KEY_ENV, OPENAI_COMPATIBLE_KEY_VALUE)],
    );
    let base = server.request(
        "POST",
        "/api/session-proposals",
        Some(&openai_compatible_session_spec()),
    );
    assert_eq!(base.status, 200, "{}", base.body);
    assert!(base.body.contains("openai-compatible"), "{}", base.body);
    for (field, public_name) in [
        ("goal", "openai-compatible"),
        ("model", "chat_completions"),
        ("planner_model", "community-mini-app"),
    ] {
        let mut spec = openai_compatible_session_spec();
        spec[field] = if field == "goal" {
            serde_json::json!(format!(
                "Create a CLI --pattern filter command for {public_name}"
            ))
        } else {
            serde_json::json!(public_name)
        };
        let response = server.request("POST", "/api/session-proposals", Some(&spec));
        assert_eq!(response.status, 200, "{field}: {}", response.body);
        if field != "goal" {
            assert!(
                response.body.contains(public_name),
                "{field}: {}",
                response.body
            );
        }
    }
    server.stop();
}

#[cfg(unix)]
#[test]
fn gate_one_refuses_a_registered_key_slice_outside_the_public_names() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp.path().join("key-slice-commandagent");
    write_openai_compatible_cli(&cli);
    let mut server = Server::start_with_openai_compatible(
        &workspace,
        &cli,
        OpenAiCompatibleHosts {
            base_url: "http://127.0.0.1:9",
            api_key_env: Some(OPENAI_COMPATIBLE_KEY_ENV),
            context_budget: Some("1000"),
        },
        &[(OPENAI_COMPATIBLE_KEY_ENV, OPENAI_COMPATIBLE_KEY_VALUE)],
    );
    let base = server.request(
        "POST",
        "/api/session-proposals",
        Some(&openai_compatible_session_spec()),
    );
    assert_eq!(base.status, 200, "{}", base.body);
    for fragment in [
        "issue1137-openai-",
        "compatible-secret",
        "secret-9876543210",
    ] {
        assert!(OPENAI_COMPATIBLE_KEY_VALUE.contains(fragment), "{fragment}");
        assert!(
            fragment.chars().count() >= commandagent::sensitive_data::MIN_SECRET_FRAGMENT_LEN,
            "{fragment}"
        );
        for (field, needle) in [
            (
                "goal",
                format!("Create a CLI --pattern filter command for {fragment}"),
            ),
            ("model", format!("before-{fragment}-after")),
            ("planner_model", format!("before-{fragment}-after")),
        ] {
            let mut spec = openai_compatible_session_spec();
            spec[field] = serde_json::json!(needle);
            let response = server.request("POST", "/api/session-proposals", Some(&spec));
            assert_eq!(
                response.status, 422,
                "{field}/{fragment}: {}",
                response.body
            );
            assert_eq!(
                response.json()["code"],
                "trial_request_invalid",
                "{field}/{fragment}"
            );
            assert!(
                !response.body.contains(fragment),
                "{field}/{fragment}: {}",
                response.body
            );
        }
    }
    server.stop();
}

#[cfg(unix)]
#[test]
fn provider_models_unsupported_error_text_is_fixed_and_does_not_echo_input() {
    let repository = tempfile::tempdir().unwrap();
    let mut server = Server::start_dashboard_only_at_repository_root(repository.path());
    for provider in ["openai-compatible", "issue1137-echoed-provider"] {
        let response = server.request_without_access(
            "GET",
            &format!("/api/provider-models?provider={provider}"),
            None,
        );
        assert_eq!(response.status, 422, "{}", response.body);
        assert_eq!(response.json()["code"], "provider_models_unsupported");
        assert_eq!(
            response.json()["error"],
            "provider does not support local model discovery"
        );
        assert!(!response.body.contains(provider), "{}", response.body);
    }
    server.stop();
}

#[cfg(unix)]
#[test]
fn openai_compatible_rejects_directive_containing_provider_key_without_saving() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp.path().join("openai-compatible-directive-commandagent");
    write_openai_compatible_cli(&cli);
    let mut server = Server::start_with_openai_compatible(
        &workspace,
        &cli,
        OpenAiCompatibleHosts {
            base_url: "http://127.0.0.1:9",
            api_key_env: Some(OPENAI_COMPATIBLE_KEY_ENV),
            context_budget: Some("1000"),
        },
        &[(OPENAI_COMPATIBLE_KEY_ENV, OPENAI_COMPATIBLE_KEY_VALUE)],
    );
    let id = launch_openai_compatible_fixture_session(&server);
    for needle in [OPENAI_COMPATIBLE_KEY_VALUE, OPENAI_COMPATIBLE_KEY_ENV] {
        let before = snapshot_files(&workspace);
        let response = server.request(
            "POST",
            &format!("/api/sessions/{id}/directives"),
            Some(&serde_json::json!({ "directive": format!("Preserve {needle} behavior") })),
        );
        assert_eq!(response.status, 422, "{}", response.body);
        assert_eq!(response.json()["code"], "trial_request_invalid");
        assert!(!response.body.contains(needle), "{}", response.body);
        assert!(
            !response.body.contains("scrubbed_directive"),
            "{}",
            response.body
        );
        assert_eq!(snapshot_files(&workspace), before);
    }
    server.stop();
}

#[cfg(unix)]
#[test]
fn openai_compatible_key_value_is_scrubbed_from_responses() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp.path().join("openai-compatible-echo-commandagent");
    write_openai_compatible_echo_cli(&cli);
    let mut server = Server::start_with_openai_compatible(
        &workspace,
        &cli,
        OpenAiCompatibleHosts {
            base_url: "http://127.0.0.1:9",
            api_key_env: Some(OPENAI_COMPATIBLE_KEY_ENV),
            context_budget: Some("1000"),
        },
        &[(OPENAI_COMPATIBLE_KEY_ENV, OPENAI_COMPATIBLE_KEY_VALUE)],
    );
    let spec = openai_compatible_session_spec();
    let proposal = server.request("POST", "/api/session-proposals", Some(&spec));
    assert_eq!(proposal.status, 200, "{}", proposal.body);
    let mut confirmed = spec;
    confirmed["confirmation_hash"] = proposal.json()["card_hash"].clone();
    let created = server.request("POST", "/api/sessions", Some(&confirmed));
    assert_eq!(created.status, 202, "{}", created.body);
    let id = created.json()["id"].as_str().unwrap().to_string();
    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);
    let events = server.request("GET", &format!("/api/sessions/{id}/events?tail=20"), None);
    assert_eq!(events.status, 200, "{}", events.body);
    assert!(
        !events.body.contains(OPENAI_COMPATIBLE_KEY_VALUE),
        "{}",
        events.body
    );
    assert!(
        !events.body.contains(OPENAI_COMPATIBLE_KEY_ENV),
        "{}",
        events.body
    );
    assert!(events.body.contains("<redacted>"), "{}", events.body);
    let artifact = server.request(
        "GET",
        &format!("/api/sessions/{id}/artifacts?path=leak.txt"),
        None,
    );
    assert_eq!(artifact.status, 200, "{}", artifact.body);
    assert!(
        !artifact.body.contains(OPENAI_COMPATIBLE_KEY_VALUE),
        "{}",
        artifact.body
    );
    assert!(artifact.body.contains("<redacted>"), "{}", artifact.body);
    let name_artifact = server.request(
        "GET",
        &format!("/api/sessions/{id}/artifacts?path=leak-name.txt"),
        None,
    );
    assert_eq!(name_artifact.status, 200, "{}", name_artifact.body);
    assert!(
        !name_artifact.body.contains(OPENAI_COMPATIBLE_KEY_ENV),
        "{}",
        name_artifact.body
    );
    assert!(
        name_artifact.body.contains("<redacted>"),
        "{}",
        name_artifact.body
    );
    let status = server.request("GET", &format!("/api/sessions/{id}"), None);
    assert_eq!(status.status, 200, "{}", status.body);
    assert!(
        !status.body.contains(OPENAI_COMPATIBLE_KEY_VALUE),
        "{}",
        status.body
    );
    assert!(
        !status.body.contains(OPENAI_COMPATIBLE_KEY_ENV),
        "{}",
        status.body
    );
    server.stop();
}

#[cfg(unix)]
fn launch_openai_compatible_fixture_session(server: &Server) -> String {
    let spec = openai_compatible_session_spec();
    let proposal = server.request("POST", "/api/session-proposals", Some(&spec));
    assert_eq!(proposal.status, 200, "{}", proposal.body);
    let mut confirmed = spec;
    confirmed["confirmation_hash"] = proposal.json()["card_hash"].clone();
    let created = server.request("POST", "/api/sessions", Some(&confirmed));
    assert_eq!(created.status, 202, "{}", created.body);
    let id = created.json()["id"].as_str().unwrap().to_string();
    wait_for_idle_lease(server, gui_wait::IDLE_LEASE_TIMEOUT);
    id
}

#[cfg(unix)]
fn assert_session_not_running_and_lease_idle(server: &Server, id: &str) {
    let status = server.request("GET", &format!("/api/sessions/{id}"), None);
    assert_eq!(status.status, 200, "{}", status.body);
    assert_ne!(status.json()["status"], "running", "{}", status.body);
    assert_eq!(status.json()["process_generation"], serde_json::Value::Null);
    let lease = server.request("GET", "/api/trial-workspace", None);
    assert_eq!(lease.status, 200, "{}", lease.body);
    assert_eq!(lease.json()["status"], "idle");
}

#[cfg(unix)]
#[test]
fn openai_compatible_continuation_refuses_a_changed_base_url() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp
        .path()
        .join("openai-compatible-continuation-commandagent");
    write_recovery_run_cli(&cli);
    let environment = [(OPENAI_COMPATIBLE_KEY_ENV, OPENAI_COMPATIBLE_KEY_VALUE)];

    let mut first = Server::start_with_openai_compatible(
        &workspace,
        &cli,
        OpenAiCompatibleHosts {
            base_url: "http://127.0.0.1:19001/v1",
            api_key_env: Some(OPENAI_COMPATIBLE_KEY_ENV),
            context_budget: Some("1111"),
        },
        &environment,
    );
    let id = launch_openai_compatible_fixture_session(&first);
    let run_root = runs_dir(&workspace).join(&id);
    assert!(!run_root.join("recovery-started").exists());
    first.stop();

    let mut second = Server::start_with_openai_compatible(
        &workspace,
        &cli,
        OpenAiCompatibleHosts {
            base_url: "http://127.0.0.1:19002/v1",
            api_key_env: Some(OPENAI_COMPATIBLE_KEY_ENV),
            context_budget: Some("1111"),
        },
        &environment,
    );
    let directive = second.request(
        "POST",
        &format!("/api/sessions/{id}/directives"),
        Some(&serde_json::json!({ "directive": "Preserve the verified behavior" })),
    );
    assert_eq!(directive.status, 200, "{}", directive.body);
    let hash = directive.json()["directive_hash"]
        .as_str()
        .unwrap()
        .to_string();
    let confirmed = second.request(
        "POST",
        &format!("/api/sessions/{id}/directives/{hash}"),
        None,
    );
    assert_eq!(
        confirmed.status, 412,
        "stale endpoint continuation must be a 4xx: {}",
        confirmed.body
    );
    assert_eq!(confirmed.json()["code"], "trial_confirmation_stale");
    assert!(!run_root.join("recovery-started").exists());
    assert_session_not_running_and_lease_idle(&second, &id);
    let restart_id = launch_openai_compatible_fixture_session(&second);
    assert_ne!(restart_id, id);
    second.stop();
}

#[cfg(unix)]
#[test]
fn openai_compatible_recovery_run_refuses_a_changed_context_budget() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp.path().join("openai-compatible-recovery-commandagent");
    write_recovery_run_cli(&cli);
    let environment = [(OPENAI_COMPATIBLE_KEY_ENV, OPENAI_COMPATIBLE_KEY_VALUE)];

    let mut first = Server::start_with_openai_compatible(
        &workspace,
        &cli,
        OpenAiCompatibleHosts {
            base_url: "http://127.0.0.1:19003/v1",
            api_key_env: Some(OPENAI_COMPATIBLE_KEY_ENV),
            context_budget: Some("1111"),
        },
        &environment,
    );
    let id = launch_openai_compatible_fixture_session(&first);
    let run_root = runs_dir(&workspace).join(&id);
    assert!(!run_root.join("recovery-started").exists());
    first.stop();

    let mut second = Server::start_with_openai_compatible(
        &workspace,
        &cli,
        OpenAiCompatibleHosts {
            base_url: "http://127.0.0.1:19003/v1",
            api_key_env: Some(OPENAI_COMPATIBLE_KEY_ENV),
            context_budget: Some("2222"),
        },
        &environment,
    );
    let proposal = second.request("POST", &format!("/api/sessions/{id}/recovery-runs"), None);
    assert_eq!(proposal.status, 200, "{}", proposal.body);
    let hash = proposal.json()["confirmation_hash"]
        .as_str()
        .unwrap()
        .to_string();
    let confirmed = second.request(
        "POST",
        &format!("/api/sessions/{id}/recovery-runs/{hash}"),
        Some(&serde_json::json!({ "acknowledged": true })),
    );
    assert_eq!(
        confirmed.status, 412,
        "stale endpoint Recovery Run must be a 4xx: {}",
        confirmed.body
    );
    assert_eq!(confirmed.json()["code"], "trial_confirmation_stale");
    assert!(!run_root.join("recovery-started").exists());
    assert_session_not_running_and_lease_idle(&second, &id);
    let restart_id = launch_openai_compatible_fixture_session(&second);
    assert_ne!(restart_id, id);
    second.stop();
}

#[cfg(unix)]
#[test]
fn openai_compatible_provider_model_id_rejects_control_characters() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp
        .path()
        .join("openai-compatible-model-validation-commandagent");
    write_openai_compatible_cli(&cli);
    let mut server = Server::start_with_openai_compatible(
        &workspace,
        &cli,
        OpenAiCompatibleHosts {
            base_url: "http://127.0.0.1:9",
            api_key_env: Some(OPENAI_COMPATIBLE_KEY_ENV),
            context_budget: Some("1000"),
        },
        &[(OPENAI_COMPATIBLE_KEY_ENV, OPENAI_COMPATIBLE_KEY_VALUE)],
    );
    for field in ["model", "planner_model"] {
        for value in ["bad\nmodel", "bad\rmodel", "bad\u{7f}model"] {
            let mut spec = openai_compatible_session_spec();
            spec[field] = serde_json::json!(value);
            let response = server.request("POST", "/api/session-proposals", Some(&spec));
            assert_eq!(response.status, 422, "{field} {value:?}: {}", response.body);
            assert_eq!(response.json()["code"], "trial_request_invalid");
        }
    }
    let mut multibyte = openai_compatible_session_spec();
    multibyte["model"] = serde_json::json!("モデル-日本語-é");
    multibyte["planner_model"] = serde_json::json!("モデル-日本語-é");
    let response = server.request("POST", "/api/session-proposals", Some(&multibyte));
    assert_eq!(response.status, 200, "{}", response.body);
    let mut long = openai_compatible_session_spec();
    long["model"] = serde_json::json!("x".repeat(257));
    let response = server.request("POST", "/api/session-proposals", Some(&long));
    assert_eq!(response.status, 422, "{}", response.body);
    assert_eq!(response.json()["code"], "trial_request_invalid");

    for field in ["base_url", "api_key", "api_key_env", "headers"] {
        let mut spec = openai_compatible_session_spec();
        spec[field] = serde_json::json!("http://127.0.0.1:9");
        for endpoint in ["/api/session-proposals", "/api/sessions"] {
            let mut request = spec.clone();
            if endpoint == "/api/sessions" {
                request["confirmation_hash"] =
                    serde_json::json!(format!("sha256:{}", "0".repeat(64)));
            }
            let response = server.request("POST", endpoint, Some(&request));
            assert!(
                matches!(response.status, 400 | 422),
                "{endpoint} {field}: {}",
                response.body
            );
        }
    }
    let mut think = openai_compatible_session_spec();
    think["think"] = serde_json::json!("high");
    let response = server.request("POST", "/api/session-proposals", Some(&think));
    assert_eq!(response.status, 422, "{}", response.body);
    assert_eq!(response.json()["code"], "trial_request_invalid");
    let lease = server.request("GET", "/api/trial-workspace", None);
    assert_eq!(lease.status, 200, "{}", lease.body);
    assert_eq!(lease.json()["status"], "idle");
    server.stop();
}

#[cfg(unix)]
#[test]
fn openai_compatible_recovery_run_refuses_an_unconfigured_restart() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp
        .path()
        .join("openai-compatible-unconfigured-recovery-commandagent");
    write_recovery_run_cli(&cli);
    let environment = [(OPENAI_COMPATIBLE_KEY_ENV, OPENAI_COMPATIBLE_KEY_VALUE)];

    let mut first = Server::start_with_openai_compatible(
        &workspace,
        &cli,
        OpenAiCompatibleHosts {
            base_url: "http://127.0.0.1:19004/v1",
            api_key_env: Some(OPENAI_COMPATIBLE_KEY_ENV),
            context_budget: Some("1111"),
        },
        &environment,
    );
    let id = launch_openai_compatible_fixture_session(&first);
    let run_root = runs_dir(&workspace).join(&id);
    assert!(!run_root.join("recovery-started").exists());
    first.stop();

    let mut second = Server::start(&workspace, &cli);
    let proposal = second.request("POST", &format!("/api/sessions/{id}/recovery-runs"), None);
    assert_eq!(proposal.status, 200, "{}", proposal.body);
    let hash = proposal.json()["confirmation_hash"]
        .as_str()
        .unwrap()
        .to_string();
    let confirmed = second.request(
        "POST",
        &format!("/api/sessions/{id}/recovery-runs/{hash}"),
        Some(&serde_json::json!({ "acknowledged": true })),
    );
    assert_eq!(
        confirmed.status, 412,
        "unconfigured restart Recovery Run must be a 4xx: {}",
        confirmed.body
    );
    assert_eq!(confirmed.json()["code"], "trial_confirmation_stale");
    assert!(!run_root.join("recovery-started").exists());
    assert_session_not_running_and_lease_idle(&second, &id);
    let restarted = launch_fixture_session(&second);
    assert_ne!(restarted["id"].as_str().unwrap(), id);
    wait_for_idle_lease(&second, gui_wait::IDLE_LEASE_TIMEOUT);
    second.stop();
}

#[cfg(unix)]
#[test]
fn band_means_expose_catalog_keys_and_only_matching_measurements() {
    let repository = tempfile::tempdir().unwrap();
    let runs = repository.path().join("workspace/management/runs");
    std::fs::create_dir_all(&runs).unwrap();
    std::fs::write(
        runs.join("band_summary_cli.md"),
        "\
| Family | Band status | Seconds |\n\
| --- | --- | --- |\n\
| stats | formal Window B | 60 |\n\
| stats | formal Window B | 120 |\n\
| stats | excluded | 999 |\n\
| filter | formal Window B | 30s |\n",
    )
    .unwrap();
    let mut server = Server::start_dashboard_only_at_repository_root(repository.path());

    let response = server.request_without_access("GET", "/api/band-means", None);
    assert_eq!(response.status, 200, "{}", response.body);
    let rows = response.json();
    let rows = rows.as_array().unwrap();
    let generic = rows
        .iter()
        .find(|row| row["profile"] == "python-cli" && row["family"] == "generic")
        .unwrap();
    assert_eq!(generic["intent"], "create");
    assert_eq!(generic["duration_n"], 2);
    assert_eq!(generic["average_duration_seconds"], 90.0);
    assert_eq!(
        generic["source"],
        "workspace/management/runs/band_summary_cli.md"
    );
    let filter = rows
        .iter()
        .find(|row| row["profile"] == "python-cli" && row["family"] == "filter")
        .unwrap();
    assert_eq!(filter["duration_n"], 1);
    assert_eq!(filter["average_duration_seconds"], 30.0);
    let missing = rows
        .iter()
        .find(|row| row["profile"] == "ingest" && row["family"] == "list")
        .unwrap();
    assert_eq!(missing["duration_n"], 0);
    assert!(missing["average_duration_seconds"].is_null());
    server.stop();
}

#[cfg(unix)]
#[test]
fn absent_archive_roots_serve_clean_empty_state_with_named_score_map_404() {
    let repository = tempfile::tempdir().unwrap();
    let mut server = Server::start_dashboard_only_at_repository_root(repository.path());

    let runs = server.request_without_access("GET", "/api/runs", None);
    assert_eq!(runs.status, 200, "{}", runs.body);
    assert_eq!(
        runs.json(),
        serde_json::json!({"runs": [], "total": 0}),
        "{}",
        runs.body
    );
    for path in ["/api/bands", "/api/maps", "/api/reports", "/api/suites"] {
        let response = server.request_without_access("GET", path, None);
        assert_eq!(response.status, 200, "{path}: {}", response.body);
        assert_eq!(
            response.json(),
            serde_json::json!([]),
            "{path}: {}",
            response.body
        );
    }
    let map = server.request_without_access("GET", "/api/maps/score-time.svg", None);
    assert_eq!(map.status, 404, "{}", map.body);
    assert_eq!(map.json()["code"], "resource_not_found");

    let band_means = server.request_without_access("GET", "/api/band-means", None);
    assert_eq!(band_means.status, 200, "{}", band_means.body);
    let rows = band_means.json();
    let rows = rows.as_array().unwrap();
    assert!(!rows.is_empty());
    assert!(
        rows.iter()
            .all(|row| row["duration_n"] == 0 && row["average_duration_seconds"].is_null()),
        "{}",
        band_means.body
    );

    let missing_run = server.request_without_access("GET", "/api/runs/run-100", None);
    assert_eq!(missing_run.status, 404, "{}", missing_run.body);
    server.stop();
}

#[cfg(unix)]
#[test]
fn outside_archive_roots_use_root_relative_paths_and_redact_configured_roots() {
    let repository = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let runs_root = outside.path().join("runs");
    let bench_root = outside.path().join("bench");
    let repo_root = repository.path().canonicalize().unwrap();
    std::fs::create_dir_all(runs_root.join("run-100")).unwrap();
    std::fs::create_dir_all(bench_root.join("suites")).unwrap();
    let canonical_runs = runs_root.canonicalize().unwrap();
    let canonical_bench = bench_root.canonicalize().unwrap();
    std::fs::write(
        canonical_runs.join("run-100/uat-report.md"),
        format!(
            "# Acceptance\n\nStatus: **FULL 1/1 (2026-10-01)**\n\nRun: {}\nRepo: {}\n",
            canonical_runs.display(),
            repo_root.display()
        ),
    )
    .unwrap();
    std::fs::write(canonical_runs.join("run-100/evidence.txt"), "inside\n").unwrap();
    std::fs::write(
        canonical_runs.join("band_summary_cli.md"),
        "| Family | Band status | Seconds |\n| --- | --- | --- |\n| stats | formal Window B | 60 |\n",
    )
    .unwrap();
    std::fs::write(
        canonical_runs.join("score_time_map.svg"),
        format!("<svg><text>{}</text></svg>", canonical_runs.display()),
    )
    .unwrap();
    std::fs::write(
        canonical_bench.join("example-suite.toml"),
        format!("root = \"{}\"\n", canonical_bench.display()),
    )
    .unwrap();

    let mut server =
        Server::start_with_repository_root_and_roots(repository.path(), &runs_root, &bench_root);
    let runs_text = canonical_runs.to_string_lossy().into_owned();
    let repo_text = repo_root.to_string_lossy().into_owned();
    let bench_text = canonical_bench.to_string_lossy().into_owned();

    let index = server.request_without_access("GET", "/api/runs", None);
    assert_eq!(index.status, 200, "{}", index.body);
    let index_json = index.json();
    assert_eq!(index_json["total"], 1);
    assert_eq!(index_json["runs"][0]["id"], "run-100");
    assert_eq!(
        index_json["runs"][0]["report_path"],
        "run-100/uat-report.md"
    );
    assert!(!index.body.contains(&runs_text), "{}", index.body);
    assert!(!index.body.contains(&repo_text), "{}", index.body);

    let detail = server.request_without_access("GET", "/api/runs/run-100", None);
    assert_eq!(detail.status, 200, "{}", detail.body);
    let detail_json = detail.json();
    assert_eq!(detail_json["acceptance_path"], "uat-report.md");
    let acceptance = detail_json["acceptance"].as_str().unwrap();
    assert!(
        acceptance.contains("Status: **FULL 1/1 (2026-10-01)**"),
        "{acceptance}"
    );
    assert!(acceptance.contains("<execution-root>"), "{acceptance}");
    assert!(!detail.body.contains(&runs_text), "{}", detail.body);
    assert!(!detail.body.contains(&repo_text), "{}", detail.body);

    let evidence =
        server.request_without_access("GET", "/api/runs/run-100/evidence?path=uat-report.md", None);
    assert_eq!(evidence.status, 200, "{}", evidence.body);
    assert_eq!(evidence.json()["path"], "uat-report.md");
    assert!(!evidence.body.contains(&runs_text), "{}", evidence.body);

    let means = server.request_without_access("GET", "/api/band-means", None);
    assert_eq!(means.status, 200, "{}", means.body);
    let rows = means.json();
    let generic = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["profile"] == "python-cli" && row["family"] == "generic")
        .unwrap();
    assert_eq!(generic["duration_n"], 1);
    assert_eq!(generic["average_duration_seconds"], 60.0);

    let suites = server.request_without_access("GET", "/api/suites", None);
    assert_eq!(suites.status, 200, "{}", suites.body);
    let suite_docs = suites.json();
    let suite_docs = suite_docs.as_array().unwrap();
    assert_eq!(suite_docs.len(), 1);
    assert_eq!(suite_docs[0]["path"], "example-suite.toml");
    let suite_content = suite_docs[0]["content"].as_str().unwrap();
    assert!(
        suite_content.contains("<execution-root>"),
        "{suite_content}"
    );
    assert!(!suites.body.contains(&bench_text), "{}", suites.body);

    let map_svg = server.request_without_access("GET", "/api/maps/score-time.svg", None);
    assert_eq!(map_svg.status, 200, "{}", map_svg.body);
    assert!(
        map_svg.body.contains("<execution-root>"),
        "{}",
        map_svg.body
    );
    assert!(!map_svg.body.contains(&runs_text), "{}", map_svg.body);

    let maps = server.request_without_access("GET", "/api/maps", None);
    assert_eq!(maps.status, 200, "{}", maps.body);
    assert_eq!(maps.json()[0]["path"], "score_time_map.svg");
    let bands = server.request_without_access("GET", "/api/bands", None);
    assert_eq!(bands.status, 200, "{}", bands.body);
    assert_eq!(bands.json().as_array().unwrap().len(), 1);
    let reports = server.request_without_access("GET", "/api/reports", None);
    assert_eq!(reports.status, 200, "{}", reports.body);
    assert!(
        reports
            .json()
            .as_array()
            .unwrap()
            .iter()
            .any(|report| report["path"] == "run-100/uat-report.md")
    );
    server.stop();
}

#[cfg(unix)]
#[test]
fn symlinked_archive_root_alias_is_redacted_in_responses() {
    use std::os::unix::fs::symlink;

    let base = tempfile::tempdir().unwrap();
    let repository = base.path().join("repository");
    let real = base.path().join("real-runs");
    let alias = base.path().join("alias-runs");
    let bench = base.path().join("missing-bench");
    std::fs::create_dir_all(&repository).unwrap();
    std::fs::create_dir_all(real.join("run-9")).unwrap();
    symlink(&real, &alias).unwrap();
    let alias_text = alias.to_string_lossy().into_owned();
    let real_text = real.canonicalize().unwrap().to_string_lossy().into_owned();
    std::fs::write(
        real.join("run-9/uat-report.md"),
        format!(
            "# Acceptance\n\nStatus: **FULL 1/1 (2026-10-01)**\n\nAlias: {alias_text}/run-9\nReal: {real_text}/run-9\n"
        ),
    )
    .unwrap();

    let mut server = Server::start_with_repository_root_and_roots(&repository, &alias, &bench);
    for (path, check_content) in [
        ("/api/runs", false),
        ("/api/runs/run-9", true),
        ("/api/runs/run-9/evidence?path=uat-report.md", true),
    ] {
        let response = server.request_without_access("GET", path, None);
        assert_eq!(response.status, 200, "{path}: {}", response.body);
        assert!(
            !response.body.contains(&alias_text),
            "{path}: {}",
            response.body
        );
        assert!(
            !response.body.contains(&real_text),
            "{path}: {}",
            response.body
        );
        if check_content {
            assert!(
                response.body.contains("<execution-root>"),
                "{path}: {}",
                response.body
            );
        }
    }
    server.stop();
}

#[cfg(unix)]
#[test]
fn gui_server_startup_refuses_missing_runs_root_through_symlinked_execution_root_and_dotdot_paths()
{
    use std::os::unix::fs::symlink;

    let base = tempfile::tempdir().unwrap();
    let repository = base.path().join("repository");
    let real_execution = base.path().join("real-execution");
    let execution_alias = base.path().join("execution-alias");
    let ex3 = base.path().join("ex3");
    std::fs::create_dir_all(&repository).unwrap();
    std::fs::create_dir_all(&real_execution).unwrap();
    std::fs::create_dir_all(&ex3).unwrap();
    symlink(&real_execution, &execution_alias).unwrap();

    let missing_runs = execution_alias.join(".commandagent/runs");
    let dotdot_runs = repository.join("../ex3/.commandagent/runs");
    for (execution_root, runs_root, expected) in [
        (
            execution_alias.as_path(),
            missing_runs.as_path(),
            "must be disjoint from the trial execution root",
        ),
        (
            ex3.as_path(),
            dotdot_runs.as_path(),
            "must not contain '..'",
        ),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_gui_server"))
            .args(["--port", "0", "--repository-root"])
            .arg(&repository)
            .arg("--static-dir")
            .arg(&repository)
            .arg("--execution-root")
            .arg(execution_root)
            .arg("--runs-root")
            .arg(runs_root)
            .env_remove("GUI_TRIAL_TOKEN")
            .env_remove("GUI_TRIAL_ALLOWED_ORIGINS")
            .output()
            .unwrap();
        assert!(
            !output.status.success(),
            "runs root {} unexpectedly started: {}",
            runs_root.display(),
            String::from_utf8_lossy(&output.stdout)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(expected),
            "runs root {}: {stderr}",
            runs_root.display()
        );
    }
}

#[cfg(unix)]
#[test]
fn gui_server_startup_refuses_archive_roots_overlapping_the_execution_root() {
    let repository = tempfile::tempdir().unwrap();
    let execution = tempfile::tempdir().unwrap();
    let execution_root = execution.path().canonicalize().unwrap();
    let overlapping_runs = execution_root.join(".commandagent/runs");
    for (flag, root) in [
        ("--runs-root", overlapping_runs.as_path()),
        ("--bench-root", execution_root.as_path()),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_gui_server"))
            .args(["--port", "0", "--repository-root"])
            .arg(repository.path())
            .arg("--static-dir")
            .arg(repository.path())
            .arg("--execution-root")
            .arg(&execution_root)
            .arg(flag)
            .arg(root)
            .env_remove("GUI_TRIAL_TOKEN")
            .env_remove("GUI_TRIAL_ALLOWED_ORIGINS")
            .output()
            .unwrap();
        assert!(
            !output.status.success(),
            "{flag} {} unexpectedly started: {}",
            root.display(),
            String::from_utf8_lossy(&output.stdout)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("must be disjoint from the trial execution root"),
            "{flag}: {stderr}"
        );
    }
}

#[cfg(unix)]
#[test]
fn gui_server_startup_refuses_an_existing_non_directory_archive_root() {
    let repository = tempfile::tempdir().unwrap();
    let file = repository.path().join("runs-file");
    std::fs::write(&file, "not a directory\n").unwrap();
    for (flag, path) in [
        ("--runs-root", file.as_path()),
        ("--bench-root", file.as_path()),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_gui_server"))
            .args(["--port", "0", "--repository-root"])
            .arg(repository.path())
            .arg("--static-dir")
            .arg(repository.path())
            .arg(flag)
            .arg(path)
            .env_remove("GUI_TRIAL_TOKEN")
            .env_remove("GUI_TRIAL_ALLOWED_ORIGINS")
            .output()
            .unwrap();
        assert!(
            !output.status.success(),
            "{flag} accepted a non-directory root: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("root must be a directory"),
            "{flag}: {stderr}"
        );
    }
}

#[cfg(unix)]
#[test]
fn gate_one_proposal_and_session_status_continue_without_band_mean_when_price_file_is_absent() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp.path().join("absent-price-commandagent");
    exec_fixture::stage(
        &cli,
        Some(
            "#!/bin/sh\nif [ \"${1-}\" = \"--version\" ]; then printf 'commandagent 0.1.0 test\\n'; exit 0; fi\nprintf '%s\\n' \"$@\" > \"${COMMANDAGENT_EVAL_EVENTS%/*}/delegated-args.txt\"\nprintf '%s\\n' '{\"event\":\"tui_command_stop\",\"ok\":true,\"status\":\"completed\",\"effective_profile\":\"python-cli\",\"assurance_level\":\"full\"}' > \"$COMMANDAGENT_EVAL_EVENTS\"\n",
        ),
        "755",
    );
    let missing_runs = temp.path().join("missing-runs");
    let missing_bench = temp.path().join("missing-bench");
    let mut server = Server::start_with_workspace_and_roots(
        &workspace,
        &cli,
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
        &missing_runs,
        &missing_bench,
    );
    let spec = session_spec();
    let proposal = server.request("POST", "/api/session-proposals", Some(&spec));
    assert_eq!(proposal.status, 200, "{}", proposal.body);
    let proposal_json = proposal.json();
    assert_eq!(proposal_json["price"]["duration_n"], 0);
    assert!(proposal_json["price"]["average_duration_seconds"].is_null());
    assert_eq!(proposal_json["price"]["cost_n"], 0);
    assert!(proposal_json["price"]["average_cost_usd"].is_null());
    assert!(
        proposal_json["price"]["source"]
            .as_str()
            .is_some_and(|source| source.ends_with("band_summary_cli.md")),
        "{}",
        proposal.body
    );

    let mut confirmed = spec;
    confirmed["confirmation_hash"] = proposal_json["card_hash"].clone();
    let created = server.request("POST", "/api/sessions", Some(&confirmed));
    assert_eq!(created.status, 202, "{}", created.body);
    let id = created.json()["id"].as_str().unwrap().to_string();
    let status = server.request("GET", &format!("/api/sessions/{id}"), None);
    assert_eq!(status.status, 200, "{}", status.body);
    assert!(
        status.json()["average_duration_seconds"].is_null(),
        "{}",
        status.body
    );
    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);
    server.stop();
}

#[cfg(unix)]
#[test]
fn gui_lists_and_proposes_an_external_draft_profile_with_a_local_pack() {
    let extension = tempfile::tempdir().unwrap();
    exec_fixture::stage(extension.path(), None, "700");
    let profile_dir = extension.path().join("profiles/static-site");
    std::fs::create_dir_all(&profile_dir).unwrap();
    std::fs::write(
        profile_dir.join("manifest.toml"),
        include_str!(
            "corpus/apps/issue249-draft-local-pack/extension-root/profiles/static-site/manifest.toml"
        ),
    )
    .unwrap();
    let pack_dir = extension.path().join("packs/static-guidance/1.0.0");
    std::fs::create_dir_all(pack_dir.join("materials")).unwrap();
    std::fs::write(
        pack_dir.join("assist.yaml"),
        include_str!(
            "corpus/apps/issue249-draft-local-pack/extension-root/packs/static-guidance/1.0.0/assist.yaml"
        ),
    )
    .unwrap();
    std::fs::write(
        pack_dir.join("pack.sha256"),
        include_str!(
            "corpus/apps/issue249-draft-local-pack/extension-root/packs/static-guidance/1.0.0/pack.sha256"
        ),
    )
    .unwrap();
    std::fs::write(
        pack_dir.join("materials/BRIEF.md"),
        include_str!(
            "corpus/apps/issue249-draft-local-pack/extension-root/packs/static-guidance/1.0.0/materials/BRIEF.md"
        ),
    )
    .unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let cli_root = tempfile::tempdir().unwrap();
    let cli = cli_root.path().join("draft-pack-cli.sh");
    exec_fixture::stage(
        &cli,
        Some(
            "#!/bin/sh\nif [ \"${1-}\" = \"--version\" ]; then printf 'commandagent 0.1.0 test\\n'; exit 0; fi\nenv | sort > \"${COMMANDAGENT_EVAL_EVENTS%/*}/delegated-env.txt\"\nprintf '%s\\n' '{\"event\":\"tui_command_stop\",\"ok\":true,\"status\":\"completed\",\"effective_profile\":\"static-site\",\"assurance_level\":\"static\",\"assurance_reason\":\"profile_not_admitted\",\"runtime_acceptance_status\":\"full\",\"final_acceptance_status\":\"completed\",\"release_gate_status\":\"passed\",\"stop_reason\":\"completed\"}' > \"$COMMANDAGENT_EVAL_EVENTS\"\n",
        ),
        "755",
    );
    let static_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("gui/out");
    let mut server = Server::start_with_repository_root_and_env(
        Some(workspace.path()),
        &cli,
        false,
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
        StaticExport::new(&static_root, "/"),
        Some(extension.path()),
        &[],
    );

    let response = server.request_without_access("GET", "/api/trial-options", None);
    assert_eq!(response.status, 200, "{}", response.body);
    let options: serde_json::Value = serde_json::from_str(&response.body).unwrap();
    let draft = options["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|profile| profile["id"] == "static-site")
        .unwrap();
    assert_eq!(draft["status"], "draft");
    assert_eq!(draft["assurance_ceiling"], "static");
    assert!(draft["label"].as_str().unwrap().contains("下書き"));
    assert!(
        draft["manifest_hash"]
            .as_str()
            .unwrap()
            .starts_with("sha256:")
    );

    let spec = serde_json::json!({
        "goal": "Create the requested static site",
        "profile": "static-site",
        "provider": "ollama",
        "model": "fixture-executor",
        "planner_provider": "ollama",
        "planner_model": "fixture-planner",
        "pack": null
    });
    let origin = format!("http://127.0.0.1:{}", server.port);
    let response = server.request_with_access(
        "POST",
        "/api/session-proposals",
        Some(&spec),
        None,
        Some(&origin),
    );
    assert_eq!(response.status, 200, "{}", response.body);
    let proposal: serde_json::Value = serde_json::from_str(&response.body).unwrap();
    assert_eq!(proposal["identity"]["profile"], "static-site");
    assert_eq!(proposal["identity"]["pack"]["selection"], "none");
    assert_eq!(
        proposal["identity"]["draft_manifest"]["assurance_ceiling"],
        "static"
    );
    assert!(
        proposal["card_markdown"]
            .as_str()
            .unwrap()
            .contains("draft / 未承認 / 保証上限 static")
    );
    assert_eq!(proposal["price"]["source"], "未計測");

    let mut packed = spec.clone();
    packed["pack"] = serde_json::Value::String("static-guidance@1.0.0".to_string());
    let response = server.request_with_access(
        "POST",
        "/api/session-proposals",
        Some(&packed),
        None,
        Some(&origin),
    );
    assert_eq!(response.status, 200, "{}", response.body);
    let proposal = response.json();
    assert_eq!(proposal["identity"]["profile"], "static-site");
    assert_eq!(proposal["identity"]["pack"]["selection"], "pinned");
    assert_eq!(proposal["identity"]["pack"]["source"], "local");
    assert_eq!(
        proposal["identity"]["draft_manifest"]["assurance_ceiling"],
        "static"
    );
    assert!(
        proposal["card_markdown"]
            .as_str()
            .unwrap()
            .contains("検証パックの供給元: ローカル（未承認・帯域未計測）")
    );

    packed["confirmation_hash"] = proposal["card_hash"].clone();
    let response =
        server.request_with_access("POST", "/api/sessions", Some(&packed), None, Some(&origin));
    assert_eq!(response.status, 202, "{}", response.body);
    let session_id = response.json()["id"].as_str().unwrap().to_string();
    let run_root = runs_dir(workspace.path()).join(session_id);
    let events_path = run_root.join("events.jsonl");
    let events = wait_for_event(&events_path, "tui_command_stop", DRAFT_DELEGATION_TIMEOUT);
    assert!(events.contains("\"assurance_level\":\"static\""));
    assert!(events.contains("\"assurance_reason\":\"profile_not_admitted\""));
    let delegated_env = std::fs::read_to_string(run_root.join("delegated-env.txt")).unwrap();
    assert!(
        delegated_env.contains("COMMANDAGENT_PACK_ID=static-guidance"),
        "{delegated_env}"
    );
    assert!(
        delegated_env.contains(
            "COMMANDAGENT_PACK_HASH=sha256:b1d8b936d3fee069583e8caf081a49cf3155223fbd552b0df23d07194c7bc90b"
        ),
        "{delegated_env}"
    );

    let mut wrong_pack = spec;
    wrong_pack["pack"] = serde_json::Value::String("nextjs-acme@1.0.0".to_string());
    let response = server.request_with_access(
        "POST",
        "/api/session-proposals",
        Some(&wrong_pack),
        None,
        Some(&origin),
    );
    assert_eq!(response.status, 422, "{}", response.body);
    assert!(response.body.contains("not static-site"));
    server.stop();
}

#[cfg(unix)]
#[test]
fn extension_catalog_classifies_supply_and_warns_on_stale_local_pins() {
    let mut repository_server = Server::start_dashboard_only();
    let response = repository_server.request_without_access("GET", "/api/packs", None);
    assert_eq!(response.status, 200, "{}", response.body);
    let packs: Vec<serde_json::Value> = serde_json::from_str(&response.body).unwrap();
    assert_eq!(
        packs
            .iter()
            .filter(|pack| pack["source"] == "admitted")
            .count(),
        ADMITTED_PACKS.len()
    );
    assert!(packs.iter().all(|pack| {
        pack["source"] != "admitted"
            || (pack["source_label"] == "承認済み"
                && pack["hash_matches_pin"] == true
                && pack["pin"] == pack["expected_hash"]
                && pack["trial_eligible"] == true)
    }));
    let nextjs = packs
        .iter()
        .find(|pack| pack["id"] == "nextjs-acme")
        .expect("missing unadmitted repository pack");
    assert_eq!(nextjs["source"], "repository");
    assert_eq!(nextjs["source_label"], "リポジトリ（未承認）");
    repository_server.stop();

    let extension = tempfile::tempdir().unwrap();
    exec_fixture::stage(extension.path(), None, "700");
    let stale = extension.path().join("packs/local-assist/1.0.0");
    std::fs::create_dir_all(&stale).unwrap();
    let admitted_assist = std::fs::read_to_string("packs/cli-assist/1.0.0/assist.yaml").unwrap();
    std::fs::write(
        stale.join("assist.yaml"),
        admitted_assist.replace("id: cli-assist", "id: local-assist"),
    )
    .unwrap();
    std::fs::write(stale.join("pack.sha256"), "sha256:stale\n").unwrap();

    let shadow = extension.path().join("packs/cli-assist/1.0.0");
    std::fs::create_dir_all(&shadow).unwrap();
    exec_fixture::copy(
        std::path::Path::new("packs/cli-assist/1.0.0/assist.yaml"),
        &shadow.join("assist.yaml"),
    );
    exec_fixture::copy(
        std::path::Path::new("packs/cli-assist/1.0.0/pack.sha256"),
        &shadow.join("pack.sha256"),
    );

    let incompatible = extension.path().join("packs/incompatible-pack/1.0.0");
    std::fs::create_dir_all(&incompatible).unwrap();
    let incompatible_assist = std::fs::read_to_string("packs/nextjs-acme/1.0.0/assist.yaml")
        .unwrap()
        .replace("id: nextjs-acme", "id: incompatible-pack");
    std::fs::write(incompatible.join("assist.yaml"), incompatible_assist).unwrap();
    let incompatible_hash = commandagent::planner::pack::load_directory(&incompatible)
        .unwrap()
        .hash;
    std::fs::write(
        incompatible.join("pack.sha256"),
        format!("{incompatible_hash}\n"),
    )
    .unwrap();

    let mut local_server = Server::start_dashboard_only_with_extension(extension.path());
    let response = local_server.request_without_access("GET", "/api/packs", None);
    assert_eq!(response.status, 200, "{}", response.body);
    let packs: Vec<serde_json::Value> = serde_json::from_str(&response.body).unwrap();
    let stale = packs
        .iter()
        .find(|pack| pack["id"] == "local-assist")
        .expect("missing stale local pack");
    assert_eq!(stale["source"], "local");
    assert_eq!(stale["source_label"], "ローカル（未承認・帯域未計測）");
    assert_eq!(stale["hash_matches_pin"], false);
    assert!(
        stale["warning"]
            .as_str()
            .unwrap()
            .contains("hash と pin が一致しません")
    );
    assert_eq!(stale["trial_eligible"], false);

    let shadow = packs
        .iter()
        .find(|pack| pack["id"] == "cli-assist" && pack["version"] == "1.0.0")
        .expect("missing shadowing local pack");
    assert_eq!(shadow["source"], "local");
    assert_eq!(shadow["shadowing_repository"], true);
    assert!(shadow["warning"].as_str().unwrap().contains("ローカル優先"));

    let incompatible = packs
        .iter()
        .find(|pack| pack["id"] == "incompatible-pack")
        .expect("missing incompatible local pack");
    assert_eq!(incompatible["hash_matches_pin"], true);
    assert_eq!(incompatible["conformance_ok"], false);
    assert_eq!(incompatible["trial_eligible"], false);
    assert!(
        incompatible["warning"]
            .as_str()
            .unwrap()
            .contains("profile / intent 契約と非互換")
    );

    let runtime = local_server.request_without_access("GET", "/api/runtime-status", None);
    let runtime: serde_json::Value = serde_json::from_str(&runtime.body).unwrap();
    assert_eq!(
        runtime["prerequisites"]["extension_root"]["status"],
        "ready"
    );
    assert!(
        !runtime["prerequisites"]["extension_root"]["detail"]
            .as_str()
            .unwrap()
            .contains(extension.path().to_string_lossy().as_ref()),
        "runtime response exposed the private extension-root path"
    );
    local_server.stop();
}

#[cfg(unix)]
#[test]
fn extension_supply_api_enforces_auth_origin_and_the_full_pack_lifecycle() {
    let workspace = tempfile::tempdir().unwrap();
    let extension = tempfile::tempdir().unwrap();
    exec_fixture::stage(extension.path(), None, "700");
    let cli = workspace.path().join("capture-pack-cli.sh");
    write_pack_capture_cli(&cli);
    let mut server =
        Server::start_with_extension_and_cli(workspace.path(), extension.path(), true, &cli);
    let assist = std::fs::read_to_string("packs/cli-assist/1.0.0/assist.yaml")
        .unwrap()
        .replace("id: cli-assist", "id: local-supply");
    let stage = serde_json::json!({
        "id": "local-supply",
        "version": "1.0.0",
        "files": {
            "assist.yaml": assist,
            "materials/CONVENTIONS.md": "# Local conventions\n"
        }
    });
    let origin = format!("http://127.0.0.1:{}", server.port);

    let response = server.request_with_access(
        "POST",
        "/api/extensions/packs",
        Some(&stage),
        None,
        Some(&origin),
    );
    assert_eq!(response.status, 401, "{}", response.body);
    assert_eq!(response.json()["code"], "trial_token_invalid");

    let response = server.request_with_access(
        "POST",
        "/api/extensions/packs",
        Some(&stage),
        Some(TEST_TRIAL_TOKEN),
        None,
    );
    assert_eq!(response.status, 403, "{}", response.body);
    assert_eq!(response.json()["code"], "trial_origin_not_allowed");

    let response = server.request("POST", "/api/extensions/packs", Some(&stage));
    assert_eq!(response.status, 200, "{}", response.body);
    let staged = response.json();
    let hash = staged["hash"].as_str().unwrap().to_string();
    assert!(hash.starts_with("sha256:"));
    assert_eq!(staged["status"], "staged");
    assert_eq!(staged["conformance"]["status"], "conformant");
    assert_eq!(staged["scrub"]["status"], "clean");

    let response = server.request_without_access("GET", "/api/extensions/packs", None);
    assert_eq!(response.status, 401, "{}", response.body);

    let response = server.request("GET", "/api/extensions/packs", None);
    assert_eq!(response.status, 200, "{}", response.body);
    let rows = response.json();
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["status"], "staged");
    assert_eq!(rows[0]["conformance_ok"], true);

    let response = server.request(
        "POST",
        "/api/extensions/packs/local-supply/1.0.0/verify",
        None,
    );
    assert_eq!(response.status, 200, "{}", response.body);
    assert_eq!(response.json()["hash"], hash);

    let response = server.request(
        "POST",
        "/api/extensions/packs/local-supply/1.0.0/pin",
        Some(&serde_json::json!({"hash": "sha256:not-the-observed-hash"})),
    );
    assert_eq!(response.status, 422, "{}", response.body);
    assert_eq!(response.json()["code"], "extension_verification_failed");
    assert_eq!(response.json()["report"]["hash"], hash);

    let response = server.request(
        "POST",
        "/api/extensions/packs/local-supply/1.0.0/pin",
        Some(&serde_json::json!({"hash": hash})),
    );
    assert_eq!(response.status, 204, "{}", response.body);

    let response = server.request(
        "POST",
        "/api/extensions/packs/local-supply/1.0.0/pin",
        Some(&serde_json::json!({"hash": staged["hash"]})),
    );
    assert_eq!(response.status, 409, "{}", response.body);
    assert_eq!(response.json()["code"], "extension_conflict");

    let response = server.request_without_access("GET", "/api/pack-options", None);
    assert_eq!(response.status, 200, "{}", response.body);
    let local = response.json()["packs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|pack| pack["id"] == "local-supply")
        .cloned()
        .expect("pinned local pack must be a Trial option");
    assert_eq!(local["source"], "local");
    assert_eq!(local["hash"], staged["hash"]);

    let mut proposal = session_spec();
    proposal["pack"] = serde_json::json!("local-supply@1.0.0");
    let response = server.request("POST", "/api/session-proposals", Some(&proposal));
    assert_eq!(response.status, 200, "{}", response.body);
    let proposal_response = response.json();
    assert_eq!(proposal_response["identity"]["pack"]["source"], "local");
    assert_eq!(
        proposal_response["identity"]["pack"]["hash"],
        staged["hash"]
    );

    proposal["confirmation_hash"] = proposal_response["card_hash"].clone();
    let response = server.request("POST", "/api/sessions", Some(&proposal));
    assert_eq!(response.status, 202, "{}", response.body);
    let session_id = response.json()["id"].as_str().unwrap().to_string();
    let delegated_env_path = runs_dir(workspace.path())
        .join(&session_id)
        .join("delegated-env.txt");
    let expected_env = [
        "COMMANDAGENT_PACK_ID=local-supply".to_string(),
        "COMMANDAGENT_PACK_VERSION=1.0.0".to_string(),
        format!(
            "COMMANDAGENT_PACK_HASH={}",
            staged["hash"].as_str().unwrap()
        ),
        format!(
            "COMMANDAGENT_PACK_DIRECTORY={}",
            extension
                .path()
                .canonicalize()
                .unwrap()
                .join("packs/local-supply/1.0.0")
                .display()
        ),
    ];
    let delegated_env = gui_wait::wait_for(
        &gui_wait::SystemClock::new(),
        &format!(
            "the local pack delegation in {}",
            delegated_env_path.display()
        ),
        DELEGATED_ARTIFACT_TIMEOUT,
        || match std::fs::read_to_string(&delegated_env_path) {
            Ok(contents)
                if expected_env
                    .iter()
                    .all(|expected| contents.contains(expected)) =>
            {
                gui_wait::Poll::Ready(contents)
            }
            Ok(contents) => gui_wait::Poll::Pending(format!(
                "{} has not received the local pack environment yet: {contents:?}",
                delegated_env_path.display()
            )),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                gui_wait::Poll::Pending(format!(
                    "{} has not appeared yet: {error}",
                    delegated_env_path.display()
                ))
            }
            Err(error) => gui_wait::Poll::Failed(format!(
                "could not read {}: {error}",
                delegated_env_path.display()
            )),
        },
    );
    for expected in expected_env {
        assert!(delegated_env.contains(&expected), "{delegated_env}");
    }

    let response = server.request(
        "POST",
        "/api/extensions/packs/local-supply/1.0.0/retire",
        None,
    );
    assert_eq!(response.status, 204, "{}", response.body);

    let response = server.request("GET", "/api/extensions/packs", None);
    assert_eq!(response.status, 200, "{}", response.body);
    assert_eq!(response.json()[0]["status"], "retired");
    assert_eq!(response.json()[0]["hash"], staged["hash"]);

    let response = server.request("GET", "/api/extensions/packs/local-supply/1.0.0", None);
    assert_eq!(response.status, 200, "{}", response.body);
    assert_eq!(
        response.json()["files"]["materials/CONVENTIONS.md"],
        "# Local conventions\n"
    );
    assert_eq!(response.json()["report"]["status"], "retired");

    let response = server.request("POST", "/api/extensions/packs", Some(&stage));
    assert_eq!(response.status, 409, "{}", response.body);
    assert_eq!(response.json()["code"], "extension_conflict");

    let response = server.request_without_access("GET", "/api/pack-options", None);
    assert!(
        response.json()["packs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|pack| pack["id"] != "local-supply")
    );

    let journal = std::fs::read_to_string(extension.path().join("journal.jsonl")).unwrap();
    for action in ["stage", "verify", "pin", "retire"] {
        assert!(
            journal
                .lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .any(|entry| entry["action"] == action && entry["result"] == "ok"),
            "missing successful {action} journal entry: {journal}"
        );
    }
    server.stop();
}

#[cfg(unix)]
#[test]
fn extension_supply_api_rejects_disabled_invalid_and_oversize_requests() {
    let workspace = tempfile::tempdir().unwrap();
    let mut disabled = Server::start(
        workspace.path(),
        std::path::Path::new(env!("CARGO_BIN_EXE_commandagent")),
    );
    let response = disabled.request("GET", "/api/extensions/packs", None);
    assert_eq!(response.status, 503, "{}", response.body);
    assert_eq!(response.json()["code"], "extensions_disabled");
    disabled.stop();

    let extension = tempfile::tempdir().unwrap();
    exec_fixture::stage(extension.path(), None, "700");
    let mut server = Server::start_with_extension(workspace.path(), extension.path(), true);
    let assist = std::fs::read_to_string("packs/cli-assist/1.0.0/assist.yaml").unwrap();
    for request in [
        serde_json::json!({
            "id": "../escape",
            "version": "1.0.0",
            "files": {"assist.yaml": assist.clone()}
        }),
        serde_json::json!({
            "id": "local-supply",
            "version": "1.0.0",
            "files": {"../assist.yaml": assist}
        }),
    ] {
        let response = server.request("POST", "/api/extensions/packs", Some(&request));
        assert_eq!(response.status, 400, "{}", response.body);
        assert_eq!(response.json()["code"], "extension_invalid_request");
    }

    let oversize = serde_json::json!({
        "id": "local-supply",
        "version": "1.0.0",
        "files": {"assist.yaml": "x".repeat(1024 * 1024)}
    });
    let response = server.request("POST", "/api/extensions/packs", Some(&oversize));
    assert_eq!(response.status, 413, "{}", response.body);
    assert_eq!(response.json()["code"], "extension_invalid_request");
    server.stop();
}

#[cfg(unix)]
#[test]
fn profile_supply_api_enforces_root_auth_origin_body_and_validation_boundaries() {
    let workspace = tempfile::tempdir().unwrap();
    let mut disabled = Server::start(
        workspace.path(),
        std::path::Path::new(env!("CARGO_BIN_EXE_commandagent")),
    );
    let response = disabled.request("GET", "/api/extensions/profiles", None);
    assert_eq!(response.status, 503, "{}", response.body);
    assert_eq!(response.json()["code"], "extensions_disabled");
    disabled.stop();

    let extension = tempfile::tempdir().unwrap();
    exec_fixture::stage(extension.path(), None, "700");
    let mut server = Server::start_with_extension(workspace.path(), extension.path(), true);
    let content = include_str!(
        "corpus/apps/issue372-draft-profile-supply/extension-root/profiles/neutral-profile/manifest.toml"
    );
    let preview = serde_json::json!({
        "path": "profiles/neutral-profile/manifest.toml",
        "content": content,
    });
    let origin = format!("http://127.0.0.1:{}", server.port);

    let response = server.request_with_access(
        "POST",
        "/api/extensions/profiles/preview",
        Some(&preview),
        None,
        Some(&origin),
    );
    assert_eq!(response.status, 401, "{}", response.body);
    assert_eq!(response.json()["code"], "profile_auth_failed");

    let response = server.request_with_access(
        "POST",
        "/api/extensions/profiles/preview",
        Some(&preview),
        Some(TEST_TRIAL_TOKEN),
        None,
    );
    assert_eq!(response.status, 403, "{}", response.body);
    assert_eq!(response.json()["code"], "profile_origin_not_allowed");

    for path in [
        "/profiles/neutral-profile/manifest.toml",
        "profiles/../neutral-profile/manifest.toml",
    ] {
        let request = serde_json::json!({"path": path, "content": preview["content"]});
        let response = server.request("POST", "/api/extensions/profiles/preview", Some(&request));
        assert_eq!(response.status, 422, "{}", response.body);
        assert_eq!(response.json()["code"], "profile_validation_failed");
    }

    let built_in = serde_json::json!({
        "path": "profiles/nextjs/manifest.toml",
        "content": commandagent::planner::profile_manifest::commands::template("nextjs"),
    });
    let response = server.request("POST", "/api/extensions/profiles/preview", Some(&built_in));
    assert_eq!(response.status, 422, "{}", response.body);
    assert_eq!(response.json()["code"], "profile_validation_failed");

    let unknown_capability = serde_json::json!({
        "path": "profiles/neutral-profile/manifest.toml",
        "content": content.replace("scaffold_files_present", "unknown_capability"),
    });
    let response = server.request(
        "POST",
        "/api/extensions/profiles/preview",
        Some(&unknown_capability),
    );
    assert_eq!(response.status, 422, "{}", response.body);
    assert_eq!(response.json()["code"], "profile_validation_failed");

    let overlay_content = include_str!(
        "corpus/apps/issue372-draft-profile-supply/extension-root/profiles/nextjs/overlay.toml"
    );
    let overlay = serde_json::json!({
        "path": "profiles/nextjs/overlay.toml",
        "content": overlay_content,
    });
    let response = server.request("POST", "/api/extensions/profiles/preview", Some(&overlay));
    assert_eq!(response.status, 200, "{}", response.body);
    assert_eq!(response.json()["kind"], "overlay");
    assert_eq!(response.json()["base_profile"], "nextjs");
    let invalid_overlay = serde_json::json!({
        "path": "profiles/nextjs/overlay.toml",
        "content": overlay_content.replace("mode = \"additive\"", "mode = \"replace\""),
    });
    let response = server.request(
        "POST",
        "/api/extensions/profiles/preview",
        Some(&invalid_overlay),
    );
    assert_eq!(response.status, 422, "{}", response.body);
    assert_eq!(response.json()["code"], "profile_validation_failed");

    let unknown = serde_json::json!({
        "path": "profiles/neutral-profile/manifest.toml",
        "content": preview["content"],
        "unknown": true,
    });
    let response = server.request("POST", "/api/extensions/profiles/preview", Some(&unknown));
    assert_eq!(response.status, 400, "{}", response.body);
    assert_eq!(response.json()["code"], "profile_invalid_request");

    let oversize = serde_json::json!({
        "path": "profiles/neutral-profile/manifest.toml",
        "content": "x".repeat(256 * 1024 + 1),
    });
    let response = server.request("POST", "/api/extensions/profiles/preview", Some(&oversize));
    assert_eq!(response.status, 413, "{}", response.body);
    assert_eq!(response.json()["code"], "profile_body_too_large");
    server.stop();
}

#[cfg(unix)]
#[test]
fn profile_supply_api_previews_registers_idempotently_and_requires_restart() {
    let workspace = tempfile::tempdir().unwrap();
    let extension = tempfile::tempdir().unwrap();
    exec_fixture::stage(extension.path(), None, "700");
    let content = include_str!(
        "corpus/apps/issue372-draft-profile-supply/extension-root/profiles/neutral-profile/manifest.toml"
    );
    let path = "profiles/neutral-profile/manifest.toml";
    let request = serde_json::json!({"path": path, "content": content});

    let mut server = Server::start_with_extension(workspace.path(), extension.path(), true);
    let response = server.request("POST", "/api/extensions/profiles/preview", Some(&request));
    assert_eq!(response.status, 200, "{}", response.body);
    let preview = response.json();
    let hash = preview["hash"].as_str().unwrap().to_string();
    assert_eq!(preview["id"], "neutral-profile");
    assert_eq!(preview["path"], path);
    assert_eq!(preview["source"], "local");
    assert_eq!(preview["status"], "draft");
    assert_eq!(preview["assurance_ceiling"], "static");

    let stale = serde_json::json!({
        "path": path,
        "content": request["content"],
        "expected_hash": "sha256:stale",
    });
    let response = server.request("POST", "/api/extensions/profiles/register", Some(&stale));
    assert_eq!(response.status, 409, "{}", response.body);
    assert_eq!(response.json()["code"], "profile_confirmation_stale");

    let register = serde_json::json!({
        "path": path,
        "content": request["content"],
        "expected_hash": hash,
    });
    let response = server.request("POST", "/api/extensions/profiles/register", Some(&register));
    assert_eq!(response.status, 200, "{}", response.body);
    let saved = response.json();
    assert_eq!(saved["saved"], true);
    assert_eq!(saved["idempotent"], false);
    assert_eq!(saved["restart_required"], true);
    assert!(
        saved["restart_instruction"]
            .as_str()
            .unwrap()
            .contains("再起動")
    );
    assert_eq!(
        std::fs::read_to_string(extension.path().join(path)).unwrap(),
        request["content"].as_str().unwrap()
    );

    let response = server.request("GET", "/api/extensions/profiles", None);
    assert_eq!(response.status, 200, "{}", response.body);
    let catalog = response.json();
    assert_eq!(catalog[0]["hash"], register["expected_hash"]);
    assert_eq!(catalog[0]["path"], path);
    assert!(
        !catalog[0]["path"]
            .as_str()
            .unwrap()
            .contains(extension.path().to_string_lossy().as_ref())
    );
    assert_eq!(catalog[0]["available"], false);
    assert_eq!(catalog[0]["restart_required"], true);

    let response = server.request_without_access("GET", "/api/trial-options", None);
    assert!(
        response.json()["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .all(|profile| profile["id"] != "neutral-profile")
    );

    let response = server.request("POST", "/api/extensions/profiles/register", Some(&register));
    assert_eq!(response.status, 200, "{}", response.body);
    assert_eq!(response.json()["idempotent"], true);

    let changed_content = request["content"].as_str().unwrap().replace(
        "display_name = \"Neutral profile\"",
        "display_name = \"Changed\"",
    );
    let changed = serde_json::json!({"path": path, "content": changed_content});
    let response = server.request("POST", "/api/extensions/profiles/preview", Some(&changed));
    assert_eq!(response.status, 200, "{}", response.body);
    let changed_hash = response.json()["hash"].as_str().unwrap().to_string();
    let changed_register = serde_json::json!({
        "path": path,
        "content": changed["content"],
        "expected_hash": changed_hash,
    });
    let response = server.request(
        "POST",
        "/api/extensions/profiles/register",
        Some(&changed_register),
    );
    assert_eq!(response.status, 409, "{}", response.body);
    assert_eq!(response.json()["code"], "profile_conflict");
    assert_eq!(
        std::fs::read_to_string(extension.path().join(path)).unwrap(),
        request["content"].as_str().unwrap()
    );

    let journal = std::fs::read_to_string(extension.path().join("journal.jsonl")).unwrap();
    assert!(journal.contains("\"action\":\"profile_register\""));
    assert!(journal.contains("\"result\":\"ok\""));
    assert!(journal.contains("\"result\":\"error\""));
    assert!(!journal.contains("display_name"), "{journal}");
    server.stop();

    let mut restarted = Server::start_with_extension(workspace.path(), extension.path(), true);
    let response = restarted.request("GET", "/api/extensions/profiles", None);
    assert_eq!(response.status, 200, "{}", response.body);
    let catalog = response.json();
    assert_eq!(catalog[0]["available"], true);
    assert_eq!(catalog[0]["restart_required"], false);
    assert_eq!(catalog[0]["hash"], register["expected_hash"]);

    let options = restarted.request_without_access("GET", "/api/trial-options", None);
    let draft = options.json()["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|profile| profile["id"] == "neutral-profile")
        .cloned()
        .expect("saved profile must become a Trial candidate after restart");
    assert_eq!(draft["status"], "draft");
    assert_eq!(draft["manifest_hash"], register["expected_hash"]);
    assert_eq!(draft["assurance_ceiling"], "static");

    let mut proposal = session_spec();
    proposal["profile"] = serde_json::json!("neutral-profile");
    proposal["pack"] = serde_json::Value::Null;
    let response = restarted.request("POST", "/api/session-proposals", Some(&proposal));
    assert_eq!(response.status, 200, "{}", response.body);
    let identity = &response.json()["identity"];
    assert_eq!(
        identity["draft_manifest"]["hash"],
        register["expected_hash"]
    );
    assert_eq!(identity["draft_manifest"]["assurance_ceiling"], "static");
    restarted.stop();
}

#[cfg(unix)]
#[test]
fn run_index_reports_total_before_limit_and_normalized_status_state() {
    let repository = tempfile::tempdir().unwrap();
    let runs_root = repository.path().join("workspace/management/runs");
    for index in 0..101 {
        let run_root = runs_root.join(format!("run-{index:03}"));
        std::fs::create_dir_all(&run_root).unwrap();
        if index == 100 {
            std::fs::write(
                run_root.join("uat-report.md"),
                "# Acceptance\n\nStatus: **FULL 3/3 (2026-08-03)**\n",
            )
            .unwrap();
        } else if index >= 20 {
            std::fs::write(
                run_root.join("uat-report.md"),
                "# Recorded UAT report without an explicit verdict\n",
            )
            .unwrap();
        }
    }
    let mut server = Server::start_dashboard_only_at_repository_root(repository.path());

    let response = server.request_without_access("GET", "/api/runs", None);
    assert_eq!(response.status, 200, "{}", response.body);
    let index: serde_json::Value = serde_json::from_str(&response.body).unwrap();
    assert_eq!(index["total"], 101);
    let runs = index["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 100);
    assert!(runs.iter().all(|run| run["id"] != "run-000"));

    let summary = runs
        .iter()
        .find(|run| run["id"] == "run-100")
        .unwrap_or_else(|| panic!("missing normalized fixture: {runs:?}"));
    let fields = summary.as_object().unwrap();
    for field in [
        "id",
        "modified_epoch_seconds",
        "report_path",
        "status",
        "status_text",
        "state",
    ] {
        assert!(fields.contains_key(field), "missing {field}: {summary}");
    }
    assert_eq!(fields.len(), 6, "unexpected RunSummary schema: {summary}");
    assert_eq!(summary["status"], "FULL 3/3 (2026-08-03)");
    assert_eq!(summary["status_text"], "FULL 3/3 (2026-08-03)");
    assert_eq!(summary["state"], "pass");
    assert_eq!(
        summary["report_path"],
        "workspace/management/runs/run-100/uat-report.md"
    );

    let recorded = runs
        .iter()
        .find(|run| run["id"] == "run-020")
        .unwrap_or_else(|| panic!("missing report-only fixture: {runs:?}"));
    assert_eq!(recorded["status_text"], "recorded");
    assert_eq!(recorded["state"], "pending");

    let missing = runs
        .iter()
        .find(|run| run["id"] == "run-019")
        .unwrap_or_else(|| panic!("missing no-report fixture: {runs:?}"));
    assert_eq!(missing["status_text"], "not recorded");
    assert_eq!(missing["state"], "unknown");

    let unknown_count = runs.iter().filter(|run| run["state"] == "unknown").count();
    assert!(
        unknown_count * 5 <= runs.len(),
        "unknown share exceeds 20 percent: {unknown_count}/{}",
        runs.len()
    );
    server.stop();
}

#[test]
fn gui_server_requires_a_runtime_token_when_trial_token_auth_is_on() {
    let workspace = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_gui_server"))
        .args(["--port", "0", "--base-path", "/"])
        .arg("--repository-root")
        .arg(env!("CARGO_MANIFEST_DIR"))
        .arg("--execution-root")
        .arg(workspace.path())
        .args(["--trial-token-auth", "on"])
        .env_remove("GUI_TRIAL_TOKEN")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("GUI_TRIAL_TOKEN is required when --trial-token-auth is on"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
#[test]
fn gui_server_defaults_trial_token_auth_to_off() {
    let workspace = tempfile::tempdir().unwrap();
    let mut server = Server::start_without_trial_token(
        workspace.path(),
        std::path::Path::new(env!("CARGO_BIN_EXE_commandagent")),
    );

    let runtime = server.request_without_access("GET", "/api/runtime-status", None);
    assert_eq!(runtime.status, 200, "{}", runtime.body);
    let runtime: serde_json::Value = serde_json::from_str(&runtime.body).unwrap();
    assert_eq!(runtime["trial_available"], true);
    assert_eq!(runtime["trial_token_auth_enabled"], false);
    for prerequisite in [
        "execution_root",
        "commandagent_binary",
        "trial_authentication",
    ] {
        assert_eq!(runtime["prerequisites"][prerequisite]["status"], "ready");
    }
    assert_eq!(
        runtime["prerequisites"]["extension_root"]["status"],
        "unconfigured"
    );

    let index = server.request_without_access("GET", "/api/sessions", None);
    assert_eq!(index.status, 200, "{}", index.body);

    let origin = format!("http://127.0.0.1:{}", server.port);
    let proposal = server.request_with_access(
        "POST",
        "/api/session-proposals",
        Some(&session_spec()),
        None,
        Some(&origin),
    );
    assert_eq!(proposal.status, 200, "{}", proposal.body);

    let cross_site_unsafe =
        server.request_without_access("POST", "/api/session-proposals", Some(&session_spec()));
    assert_eq!(cross_site_unsafe.status, 403, "{}", cross_site_unsafe.body);
    assert_error(
        &cross_site_unsafe,
        "trial_origin_not_allowed",
        "trial request origin is not allowed",
    );
    server.stop();
}

#[cfg(unix)]
#[test]
fn gui_server_rejects_repository_workspace_overlap_and_symlink_aliases() {
    use std::os::unix::fs::symlink;

    let repository = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let temp = tempfile::tempdir().unwrap();
    let alias = temp.path().join("repository-alias");
    let repository_child = repository.join("gui");
    symlink(repository, &alias).unwrap();
    for workspace in [
        repository,
        repository.parent().unwrap(),
        repository_child.as_path(),
        &alias,
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_gui_server"))
            .args(["--port", "0", "--base-path", "/"])
            .arg("--repository-root")
            .arg(repository)
            .arg("--execution-root")
            .arg(workspace)
            .env("GUI_TRIAL_TOKEN", TEST_TRIAL_TOKEN)
            .output()
            .unwrap();
        assert!(!output.status.success(), "accepted {}", workspace.display());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("must be disjoint"),
            "stderr for {}: {}",
            workspace.display(),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[cfg(unix)]
#[test]
fn gui_server_revalidates_the_workspace_before_dispatch() {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().unwrap();
    let first = temp.path().join("first");
    let second = temp.path().join("second");
    std::fs::create_dir_all(&first).unwrap();
    std::fs::create_dir_all(&second).unwrap();
    let alias = temp.path().join("trial-workspace");
    symlink(&first, &alias).unwrap();
    let mut server = Server::start(
        &alias,
        std::path::Path::new(env!("CARGO_BIN_EXE_commandagent")),
    );
    let spec = session_spec();
    let proposal = server.request("POST", "/api/session-proposals", Some(&spec));
    assert_eq!(proposal.status, 200, "{}", proposal.body);
    let proposal: serde_json::Value = serde_json::from_str(&proposal.body).unwrap();

    std::fs::remove_file(&alias).unwrap();
    symlink(&second, &alias).unwrap();
    let mut confirmed = spec;
    confirmed["confirmation_hash"] = proposal["card_hash"].clone();
    let response = server.request("POST", "/api/sessions", Some(&confirmed));
    assert_eq!(response.status, 409, "{}", response.body);
    assert_eq!(response.json()["code"], "trial_workspace_conflict");
    assert!(response.body.contains("changed or became unavailable"));
    assert!(!response.body.contains(first.to_string_lossy().as_ref()));
    assert!(!response.body.contains(second.to_string_lossy().as_ref()));
    server.stop();
}

#[cfg(unix)]
#[test]
fn gui_stop_is_generation_bound_idempotent_and_records_cli_interruption() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp.path().join("interruptible-commandagent");
    exec_fixture::stage(
        &cli,
        Some(
            r#"#!/bin/sh
if [ "${1-}" = "--version" ]; then printf 'commandagent 0.1.0 test\n'; exit 0; fi
trap 'sleep 0.5; printf "%s\n" "{\"event\":\"tui_command_stop\",\"status\":\"interrupted\",\"task_status\":\"interrupted\",\"command_completion_state\":\"interrupted\",\"ok\":false,\"effective_profile\":\"python-cli\",\"assurance_level\":\"none\",\"stop_reason\":\"interrupted by user\"}" >> "$COMMANDAGENT_EVAL_EVENTS"; kill "$child" 2>/dev/null; wait "$child" 2>/dev/null; exit 130' INT
printf '%s\n' '{"event":"tui_command_start"}' >> "$COMMANDAGENT_EVAL_EVENTS"
tail -f /dev/null &
child=$!
printf '%s\n' "$child" > "${COMMANDAGENT_EVAL_EVENTS%/*}/descendant.pid"
wait "$child"
"#,
        ),
        "755",
    );
    let mut server = Server::start(&workspace, &cli);
    let created = launch_fixture_session(&server);
    let id = created["id"].as_str().unwrap();
    let generation = created["process_generation"].as_str().unwrap();
    let stop_path = format!("/api/sessions/{id}/stop");
    let stop_body = serde_json::json!({ "generation": generation });
    let run_root = runs_dir(&workspace).join(id);
    let clock = gui_wait::SystemClock::new();
    gui_wait::wait_for_descendant_pid(
        &clock,
        &run_root.join("descendant.pid"),
        "the delegated CLI pid",
        gui_wait::DESCENDANT_READY_TIMEOUT,
    );

    let unauthorized = server.request_without_access("POST", &stop_path, Some(&stop_body));
    assert_eq!(unauthorized.status, 401, "{}", unauthorized.body);
    let origin = format!("http://127.0.0.1:{}", server.port);
    let missing_origin = server.request_with_access(
        "POST",
        &stop_path,
        Some(&stop_body),
        Some(TEST_TRIAL_TOKEN),
        None,
    );
    assert_eq!(missing_origin.status, 403, "{}", missing_origin.body);
    let wrong_origin = server.request_with_access(
        "POST",
        &stop_path,
        Some(&stop_body),
        Some(TEST_TRIAL_TOKEN),
        Some("https://attacker.invalid"),
    );
    assert_eq!(wrong_origin.status, 403, "{}", wrong_origin.body);
    let invalid_id = server.request("POST", "/api/sessions/not-a-session/stop", Some(&stop_body));
    assert_eq!(invalid_id.status, 404, "{}", invalid_id.body);
    let foreign_id = "0198b9c8-fab8-7000-8000-000000000408";
    let foreign = server.request(
        "POST",
        &format!("/api/sessions/{foreign_id}/stop"),
        Some(&stop_body),
    );
    assert_eq!(foreign.status, 404, "{}", foreign.body);
    let stale_generation = server.request(
        "POST",
        &stop_path,
        Some(&serde_json::json!({
            "generation": "0198b9c8-fab8-7000-8000-000000000409"
        })),
    );
    assert_eq!(stale_generation.status, 409, "{}", stale_generation.body);

    let accepted = server.request_with_access(
        "POST",
        &stop_path,
        Some(&stop_body),
        Some(TEST_TRIAL_TOKEN),
        Some(&origin),
    );
    assert_eq!(accepted.status, 202, "{}", accepted.body);
    assert_eq!(accepted.json()["status"], "stopping");
    assert_eq!(accepted.json()["process_generation"], generation);
    let duplicate = server.request("POST", &stop_path, Some(&stop_body));
    assert_eq!(duplicate.status, 202, "{}", duplicate.body);
    assert_eq!(duplicate.json()["status"], "already_stopping");

    let events_path = run_root.join("events.jsonl");
    let events = gui_wait::wait_for_stop_evidence(
        &clock,
        &events_path,
        id,
        generation,
        gui_wait::STOP_EVIDENCE_TIMEOUT,
    )
    .events_log;
    let parsed = parse_json_lines(&events);
    let cli_stop = parsed
        .iter()
        .find(|event| event["event"] == "tui_command_stop")
        .unwrap();
    assert_eq!(cli_stop["status"], "interrupted");
    assert_eq!(cli_stop["ok"], false);
    let server_stop = parsed
        .iter()
        .find(|event| event["event"] == "gui_trial_stop_completed")
        .unwrap();
    assert_eq!(server_stop["exit_code"], 130);
    assert_eq!(server_stop["forced"], false);
    assert_eq!(server_stop["process_tree_gone"], true);
    assert_eq!(server_stop["cli_terminal_observed"], true);
    assert_process_group_absent(server_stop["process_group"].as_i64().unwrap() as i32);
    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);

    let status = server.request("GET", &format!("/api/sessions/{id}"), None);
    assert_eq!(status.status, 200, "{}", status.body);
    assert_eq!(status.json()["gate"], "gate_4");
    assert_eq!(status.json()["status"], "interrupted");
    let terminal_stop = server.request("POST", &stop_path, Some(&stop_body));
    assert_eq!(terminal_stop.status, 409, "{}", terminal_stop.body);
    server.stop();
}

/// Issue #1257: a `gui_server` started with `SIGINT` ignored (daemon, CI
/// harness, shell background job) must still stop the delegated CLI
/// gracefully. `prepare_command` resets the inherited SIG_IGN to `SIG_DFL`
/// before `exec`, so the delegated `INT` trap runs and the stop records
/// `exit_code: 130` with `forced: false` and `cli_terminal_observed: true`.
/// Only the started `gui_server` child ignores `SIGINT`; this test process
/// keeps its own disposition.
#[cfg(unix)]
#[test]
fn gui_stop_resets_inherited_ignored_sigint_for_the_delegated_cli() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp.path().join("inherited-ignored-sigint-commandagent");
    exec_fixture::stage(
        &cli,
        Some(
            r#"#!/bin/sh
if [ "${1-}" = "--version" ]; then printf 'commandagent 0.1.0 test\n'; exit 0; fi
trap 'printf "%s\n" "{\"event\":\"tui_command_stop\",\"status\":\"interrupted\",\"task_status\":\"interrupted\",\"command_completion_state\":\"interrupted\",\"ok\":false,\"effective_profile\":\"python-cli\",\"assurance_level\":\"none\",\"stop_reason\":\"interrupted by user\"}" >> "$COMMANDAGENT_EVAL_EVENTS"; kill "$child" 2>/dev/null; wait "$child" 2>/dev/null; exit 130' INT
printf '%s\n' '{"event":"tui_command_start"}' >> "$COMMANDAGENT_EVAL_EVENTS"
tail -f /dev/null &
child=$!
printf '%s\n' "$child" > "${COMMANDAGENT_EVAL_EVENTS%/*}/descendant.pid"
wait "$child"
"#,
        ),
        "755",
    );
    let mut server = Server::start_with_ignored_sigint(&workspace, &cli);
    let created = launch_fixture_session(&server);
    let id = created["id"].as_str().unwrap();
    let generation = created["process_generation"].as_str().unwrap();
    let run_root = runs_dir(&workspace).join(id);
    let clock = gui_wait::SystemClock::new();
    gui_wait::wait_for_descendant_pid(
        &clock,
        &run_root.join("descendant.pid"),
        "the delegated CLI pid",
        gui_wait::DESCENDANT_READY_TIMEOUT,
    );

    let accepted = server.request(
        "POST",
        &format!("/api/sessions/{id}/stop"),
        Some(&serde_json::json!({ "generation": generation })),
    );
    assert_eq!(accepted.status, 202, "{}", accepted.body);
    let events = gui_wait::wait_for_stop_evidence(
        &clock,
        &run_root.join("events.jsonl"),
        id,
        generation,
        gui_wait::STOP_EVIDENCE_TIMEOUT,
    )
    .events_log;
    let parsed = parse_json_lines(&events);
    let cli_stop = parsed
        .iter()
        .find(|event| event["event"] == "tui_command_stop")
        .expect("the delegated CLI never recorded its interrupted trap");
    assert_eq!(cli_stop["status"], "interrupted");
    assert_eq!(cli_stop["ok"], false);
    let server_stop = parsed
        .iter()
        .find(|event| event["event"] == "gui_trial_stop_completed")
        .expect("no gui_trial_stop_completed event");
    assert_eq!(server_stop["forced"], false);
    assert_eq!(server_stop["cli_terminal_observed"], true);
    assert_eq!(server_stop["exit_code"], 130);
    assert_eq!(server_stop["process_tree_gone"], true);
    assert_process_group_absent(server_stop["process_group"].as_i64().unwrap() as i32);
    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);
    server.stop();
}

#[cfg(unix)]
#[test]
fn gui_stop_force_kills_the_exact_process_group_without_false_success() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp.path().join("ignores-sigint-commandagent");
    exec_fixture::stage(
        &cli,
        Some(
            r#"#!/bin/sh
if [ "${1-}" = "--version" ]; then printf 'commandagent 0.1.0 test\n'; exit 0; fi
trap '' INT
printf '%s\n' '{"event":"tui_command_start"}' >> "$COMMANDAGENT_EVAL_EVENTS"
sleep 30 &
child=$!
printf '%s\n' "$child" > "${COMMANDAGENT_EVAL_EVENTS%/*}/descendant.pid"
wait "$child"
"#,
        ),
        "755",
    );
    let mut server = Server::start(&workspace, &cli);
    let created = launch_fixture_session(&server);
    let id = created["id"].as_str().unwrap();
    let generation = created["process_generation"].as_str().unwrap();
    let run_root = runs_dir(&workspace).join(id);
    let clock = gui_wait::SystemClock::new();
    gui_wait::wait_for_descendant_pid(
        &clock,
        &run_root.join("descendant.pid"),
        "the delegated CLI pid",
        gui_wait::DESCENDANT_READY_TIMEOUT,
    );

    let accepted = server.request(
        "POST",
        &format!("/api/sessions/{id}/stop"),
        Some(&serde_json::json!({ "generation": generation })),
    );
    assert_eq!(accepted.status, 202, "{}", accepted.body);
    let events = gui_wait::wait_for_stop_evidence(
        &clock,
        &run_root.join("events.jsonl"),
        id,
        generation,
        gui_wait::STOP_EVIDENCE_TIMEOUT,
    )
    .events_log;
    let parsed = parse_json_lines(&events);
    assert!(
        parsed
            .iter()
            .all(|event| event["event"] != "tui_command_stop")
    );
    let server_stop = parsed
        .iter()
        .find(|event| event["event"] == "gui_trial_stop_completed")
        .unwrap();
    assert_eq!(server_stop["status"], "interrupted");
    assert_eq!(server_stop["ok"], false);
    assert_eq!(server_stop["forced"], true);
    assert_eq!(server_stop["process_tree_gone"], true);
    assert_eq!(server_stop["cli_terminal_observed"], false);
    assert_eq!(server_stop["failure_kind"], "gui_trial_stop_forced");
    assert_process_group_absent(server_stop["process_group"].as_i64().unwrap() as i32);
    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);
    let status = server.request("GET", &format!("/api/sessions/{id}"), None);
    assert_eq!(status.json()["gate"], "gate_4");
    assert_eq!(status.json()["status"], "interrupted");
    assert_ne!(status.json()["status"], "completed");
    server.stop();
}

#[cfg(unix)]
#[test]
fn gui_stop_targets_the_confirmed_directive_process_generation() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp.path().join("continuation-commandagent");
    let initial_events =
        include_str!("fixtures/gui_cli_events.jsonl").replace(char::from(39), "'\\''");
    let script = format!(
        r#"#!/bin/sh
if [ "${{1-}}" = "--version" ]; then printf 'commandagent 0.1.0 test\n'; exit 0; fi
case " $* " in
  *" --run-ultra-plan "*)
    trap 'printf "%s\n" "{{\"event\":\"tui_command_stop\",\"status\":\"interrupted\",\"task_status\":\"interrupted\",\"command_completion_state\":\"interrupted\",\"ok\":false,\"effective_profile\":\"python-cli\",\"assurance_level\":\"none\",\"stop_reason\":\"interrupted by user\"}}" >> "$COMMANDAGENT_EVAL_EVENTS"; kill "$child" 2>/dev/null; wait "$child" 2>/dev/null; exit 130' INT
    tail -f /dev/null &
    child=$!
    printf '%s\n' "$child" > "${{COMMANDAGENT_EVAL_EVENTS%/*}}/continuation.pid"
    wait "$child"
    ;;
  *) printf '%s' '{}' > "$COMMANDAGENT_EVAL_EVENTS" ;;
esac
"#,
        initial_events
    );
    exec_fixture::stage(&cli, Some(&script), "755");
    let mut server = Server::start(&workspace, &cli);
    let created = launch_fixture_session(&server);
    let id = created["id"].as_str().unwrap();
    let initial_generation = created["process_generation"].as_str().unwrap();
    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);

    let directive = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives"),
        Some(&serde_json::json!({
            "directive": "Preserve the verified behavior",
            "permission": "any_file",
            "targets": []
        })),
    );
    assert_eq!(directive.status, 200, "{}", directive.body);
    let hash = directive.json()["directive_hash"]
        .as_str()
        .unwrap()
        .to_string();
    let continued = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives/{hash}"),
        Some(&serde_json::json!({ "permission": "any_file", "targets": [] })),
    );
    assert_eq!(continued.status, 202, "{}", continued.body);
    let generation = continued.json()["process_generation"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(generation, initial_generation);
    let run_root = runs_dir(&workspace).join(id);
    let clock = gui_wait::SystemClock::new();
    gui_wait::wait_for_descendant_pid(
        &clock,
        &run_root.join("continuation.pid"),
        "the delegated CLI pid",
        gui_wait::DESCENDANT_READY_TIMEOUT,
    );

    let stale = server.request(
        "POST",
        &format!("/api/sessions/{id}/stop"),
        Some(&serde_json::json!({ "generation": initial_generation })),
    );
    assert_eq!(stale.status, 409, "{}", stale.body);
    let accepted = server.request(
        "POST",
        &format!("/api/sessions/{id}/stop"),
        Some(&serde_json::json!({ "generation": generation })),
    );
    assert_eq!(accepted.status, 202, "{}", accepted.body);
    let events = gui_wait::wait_for_stop_evidence(
        &clock,
        &run_root.join("events.jsonl"),
        id,
        &generation,
        gui_wait::STOP_EVIDENCE_TIMEOUT,
    )
    .events_log;
    let current = events
        .split("\"event\":\"human_directive_continuation_started\"")
        .last()
        .unwrap();
    assert!(current.contains("\"event\":\"tui_command_stop\""));
    assert!(current.contains("\"status\":\"interrupted\""));
    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);
    server.stop();
}

#[cfg(unix)]
#[test]
fn spawn_failure_reports_the_binary_and_releases_the_workspace() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp.path().join("missing-commandagent");
    let mut server = Server::start(&workspace, &cli);
    let spec = session_spec();
    let proposal = server.request("POST", "/api/session-proposals", Some(&spec));
    assert_eq!(proposal.status, 200, "{}", proposal.body);
    let proposal: serde_json::Value = serde_json::from_str(&proposal.body).unwrap();
    let mut confirmed = spec;
    confirmed["confirmation_hash"] = proposal["card_hash"].clone();

    let failed = server.request("POST", "/api/sessions", Some(&confirmed));
    assert_eq!(failed.status, 500, "{}", failed.body);
    assert_eq!(failed.json()["code"], "trial_internal_error");
    assert!(
        failed.body.contains(cli.to_string_lossy().as_ref()),
        "{}",
        failed.body
    );
    assert!(
        failed.body.contains("No such file or directory") && failed.body.contains("os error"),
        "{}",
        failed.body
    );
    let lease = server.request("GET", "/api/trial-workspace", None);
    assert_eq!(lease.status, 200, "{}", lease.body);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&lease.body).unwrap(),
        serde_json::json!({ "status": "idle" })
    );
    server.stop();

    write_terminal_cli(&cli);
    let mut restarted = Server::start(&workspace, &cli);
    let lease = restarted.request("GET", "/api/trial-workspace", None);
    assert_eq!(lease.status, 200, "{}", lease.body);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&lease.body).unwrap(),
        serde_json::json!({ "status": "idle" })
    );
    let created = restarted.request("POST", "/api/sessions", Some(&confirmed));
    assert_eq!(created.status, 202, "{}", created.body);
    restarted.stop();
}

#[cfg(unix)]
#[test]
fn later_gate_one_ignores_products_from_an_isolated_session_workspace() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp.path().join("session-workspace-commandagent");
    exec_fixture::stage(
        &cli,
        Some(
            "#!/bin/sh\nif [ \"${1-}\" = \"--version\" ]; then printf 'commandagent 0.1.0 test\\n'; exit 0; fi\nrun_directory=${COMMANDAGENT_EVAL_EVENTS%/*}\npwd -P > \"$run_directory/delegated-cwd.txt\"\nprintf '%s\\n' \"$@\" > \"$run_directory/delegated-args.txt\"\nmkdir -p .commandagent/plans .commandagent/evidence .commandagent/repairs\nprintf 'first-session route residue\\n' > events-list.html\nprintf 'plan\\n' > .commandagent/plans/plan.yaml\nprintf 'evidence\\n' > .commandagent/evidence/result.txt\nprintf 'repair\\n' > .commandagent/repairs/repair.md\nprintf '%s\\n' '{\"event\":\"tui_command_stop\",\"ok\":true,\"status\":\"completed\",\"assurance_level\":\"full\"}' > \"$COMMANDAGENT_EVAL_EVENTS\"\n",
        ),
        "755",
    );
    let mut server = Server::start(&workspace, &cli);

    let first = serde_json::json!({
        "goal": "HTMLスナップショットからイベント一覧を作成してください",
        "profile": "ingest",
        "provider": "ollama",
        "model": "fixture-executor",
        "planner_provider": "ollama",
        "planner_model": "fixture-planner"
    });
    let proposal = server.request("POST", "/api/session-proposals", Some(&first));
    assert_eq!(proposal.status, 200, "{}", proposal.body);
    let mut confirmed = first;
    confirmed["confirmation_hash"] = proposal.json()["card_hash"].clone();
    let created = server.request("POST", "/api/sessions", Some(&confirmed));
    assert_eq!(created.status, 202, "{}", created.body);
    let id = created.json()["id"].as_str().unwrap().to_string();

    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);

    let session_workspace = workspace.join("sessions").join(&id);
    let canonical_session_workspace = session_workspace.canonicalize().unwrap();
    let run_root = runs_dir(&workspace).join(&id);
    assert_eq!(
        std::fs::read_to_string(run_root.join("delegated-cwd.txt"))
            .unwrap()
            .trim(),
        canonical_session_workspace.to_string_lossy()
    );
    let delegated_args = std::fs::read_to_string(run_root.join("delegated-args.txt")).unwrap();
    let delegated_args = delegated_args.lines().collect::<Vec<_>>();
    assert!(
        delegated_args.windows(2).any(|arguments| {
            arguments[0] == "--cwd" && arguments[1] == canonical_session_workspace.to_string_lossy()
        }),
        "{delegated_args:?}"
    );
    for relative in [
        "events-list.html",
        ".commandagent/plans/plan.yaml",
        ".commandagent/evidence/result.txt",
        ".commandagent/repairs/repair.md",
    ] {
        assert!(
            session_workspace.join(relative).is_file(),
            "missing {relative}"
        );
        assert!(
            !workspace.join(relative).exists(),
            "product escaped to execution-root top level: {relative}"
        );
    }

    let second = serde_json::json!({
        "goal": "HTMLスナップショットからイベントのテーブル構造を作成してください",
        "profile": "ingest",
        "provider": "ollama",
        "model": "fixture-executor",
        "planner_provider": "ollama",
        "planner_model": "fixture-planner"
    });
    let proposal = server.request("POST", "/api/session-proposals", Some(&second));
    assert_eq!(proposal.status, 200, "{}", proposal.body);
    assert_eq!(proposal.json()["identity"]["task_family"], "table");
    server.stop();
}

#[cfg(unix)]
#[test]
fn delegated_session_rejects_a_symlinked_workspace_root() {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let external = temp.path().join("external-sessions");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&external).unwrap();
    symlink(&external, workspace.join("sessions")).unwrap();
    let cli = temp.path().join("terminal-commandagent");
    write_terminal_cli(&cli);
    let mut server = Server::start(&workspace, &cli);

    let spec = session_spec();
    let proposal = server.request("POST", "/api/session-proposals", Some(&spec));
    assert_eq!(proposal.status, 200, "{}", proposal.body);
    let mut confirmed = spec;
    confirmed["confirmation_hash"] = proposal.json()["card_hash"].clone();
    let response = server.request("POST", "/api/sessions", Some(&confirmed));
    assert_eq!(response.status, 500, "{}", response.body);
    assert!(response.body.contains("must be a real directory"));
    assert_eq!(std::fs::read_dir(&external).unwrap().count(), 0);
    assert_eq!(
        std::fs::read_dir(runs_dir(&workspace))
            .map(|entries| entries.count())
            .unwrap_or(0),
        0
    );
    let lease = server.request("GET", "/api/trial-workspace", None);
    assert_eq!(lease.status, 200, "{}", lease.body);
    assert_eq!(lease.json(), serde_json::json!({ "status": "idle" }));
    server.stop();
}

#[cfg(unix)]
#[test]
fn recovery_required_lease_is_exposed_by_an_authenticated_get() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let session_id = "0198b9c8-fab8-7000-8000-000000000064";
    std::fs::create_dir_all(
        workspace
            .join(".anvil/runs")
            .join(session_id)
            .join("state/boundary-confirmations"),
    )
    .unwrap();
    let mut server = Server::start(
        &workspace,
        std::path::Path::new(env!("CARGO_BIN_EXE_commandagent")),
    );

    let unauthorized = server.request_without_access("GET", "/api/trial-workspace", None);
    assert_eq!(unauthorized.status, 401, "{}", unauthorized.body);
    let lease = server.request("GET", "/api/trial-workspace", None);
    assert_eq!(lease.status, 200, "{}", lease.body);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&lease.body).unwrap(),
        serde_json::json!({
            "status": "recovery_required",
            "session_id": session_id,
        })
    );

    let spec = session_spec();
    let proposal = server.request("POST", "/api/session-proposals", Some(&spec));
    assert_eq!(proposal.status, 200, "{}", proposal.body);
    let proposal = proposal.json();
    let mut confirmed = spec;
    confirmed["confirmation_hash"] = proposal["card_hash"].clone();
    let blocked = server.request("POST", "/api/sessions", Some(&confirmed));
    assert_eq!(blocked.status, 409, "{}", blocked.body);
    assert_eq!(
        blocked.json(),
        serde_json::json!({
            "code": "trial_workspace_recovery_required",
            "error": format!(
                "trial workspace requires recovery for non-terminal session {session_id}: stop the server, confirm no process remains, move the run with the documented procedure, restart, then copy the artifacts and choose that folder in a new Trial (docs/user/gui-trial.md#workspace-lease-inspection-and-recovery)."
            ),
            "session_id": session_id,
        })
    );
    let stale_stop = server.request(
        "POST",
        &format!("/api/sessions/{session_id}/stop"),
        Some(&serde_json::json!({
            "generation": "0198b9c8-fab8-7000-8000-000000000065"
        })),
    );
    assert_eq!(stale_stop.status, 409, "{}", stale_stop.body);
    assert_eq!(
        stale_stop.json()["code"],
        "trial_workspace_recovery_required"
    );
    server.stop();
}

#[cfg(unix)]
#[test]
fn restart_recovery_copy_artifacts_into_new_trial_work_folder() {
    let temp = tempfile::tempdir().unwrap();
    let (mut server, id, workspace, execution) = directive_gate3_fixture(&temp, "    exit 1", &[]);
    let proposed = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives"),
        Some(&serde_json::json!({
            "directive": "update README.md",
            "permission": "only_these_files",
            "targets": ["README.md"]
        })),
    );
    assert_eq!(proposed.status, 200, "{}", proposed.body);
    let hash = proposed.json()["directive_hash"]
        .as_str()
        .unwrap()
        .to_string();
    let confirmed = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives/{hash}"),
        Some(&serde_json::json!({
            "permission": "only_these_files",
            "targets": ["README.md"]
        })),
    );
    assert_eq!(confirmed.status, 202, "{}", confirmed.body);
    wait_for_recovery_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);
    let lease = server.request("GET", "/api/trial-workspace", None);
    assert_eq!(
        lease.json(),
        serde_json::json!({
            "status": "recovery_required",
            "session_id": id,
        }),
        "{}",
        lease.body
    );
    let checked = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives/check-again"),
        Some(&serde_json::json!({})),
    );
    assert_eq!(checked.status, 409, "{}", checked.body);
    assert_eq!(
        checked.json()["code"],
        "trial_workspace_recovery_required",
        "{}",
        checked.body
    );
    server.stop();

    let cli = temp.path().join("directive-commandagent");
    let mut restarted = Server::start(&workspace, &cli);
    let lease = restarted.request("GET", "/api/trial-workspace", None);
    assert_eq!(
        lease.json(),
        serde_json::json!({
            "status": "recovery_required",
            "session_id": id,
        }),
        "{}",
        lease.body
    );
    let before_move_spec = session_spec();
    let before_move_proposal =
        restarted.request("POST", "/api/session-proposals", Some(&before_move_spec));
    assert_eq!(
        before_move_proposal.status, 200,
        "{}",
        before_move_proposal.body
    );
    let mut before_move_confirmed = before_move_spec;
    before_move_confirmed["confirmation_hash"] = before_move_proposal.json()["card_hash"].clone();
    let blocked = restarted.request("POST", "/api/sessions", Some(&before_move_confirmed));
    assert_eq!(blocked.status, 409, "{}", blocked.body);
    assert_eq!(
        blocked.json()["code"],
        "trial_workspace_recovery_required",
        "{}",
        blocked.body
    );
    let checked_after_restart = restarted.request(
        "POST",
        &format!("/api/sessions/{id}/directives/check-again"),
        Some(&serde_json::json!({})),
    );
    assert_eq!(
        checked_after_restart.status, 409,
        "{}",
        checked_after_restart.body
    );
    restarted.stop();

    let archive = temp.path().join("archive");
    std::fs::create_dir_all(&archive).unwrap();
    let run = runs_dir(&workspace).join(&id);
    std::fs::rename(&run, archive.join(&id)).unwrap();
    let recovered_folder = format!("recovered-{id}");
    copy_recovered_artifacts(&execution, &workspace.join(&recovered_folder));
    assert!(execution.join("README.md").is_file());
    assert!(
        workspace
            .join(&recovered_folder)
            .join("README.md")
            .is_file()
    );

    let mut recovered = Server::start(&workspace, &cli);
    let lease = recovered.request("GET", "/api/trial-workspace", None);
    assert_eq!(
        lease.json(),
        serde_json::json!({ "status": "idle" }),
        "{}",
        lease.body
    );
    let mut spec = session_spec();
    spec["working_directory"] = serde_json::json!(recovered_folder);
    let proposal = recovered.request("POST", "/api/session-proposals", Some(&spec));
    assert_eq!(proposal.status, 200, "{}", proposal.body);
    let mut confirmed = spec;
    confirmed["confirmation_hash"] = proposal.json()["card_hash"].clone();
    let created = recovered.request("POST", "/api/sessions", Some(&confirmed));
    assert_eq!(created.status, 202, "{}", created.body);
    recovered.stop();
}

#[cfg(unix)]
#[test]
fn restart_recovery_for_unfinished_follow_up_clears_after_archiving_the_run() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let archive = temp.path().join("archive");
    let session_id = "0198b9c8-fab8-7000-8000-000000000408";
    let run = workspace.join(".commandagent/runs").join(session_id);
    std::fs::create_dir_all(run.join("state/boundary-confirmations")).unwrap();
    std::fs::write(
        run.join("events.jsonl"),
        "{\"event\":\"human_directive_continuation_started\",\"host_verdict_required\":true}\n",
    )
    .unwrap();
    let cli = std::path::Path::new(env!("CARGO_BIN_EXE_commandagent"));
    let mut server = Server::start(&workspace, cli);
    let lease = server.request("GET", "/api/trial-workspace", None);
    assert_eq!(
        lease.json(),
        serde_json::json!({
            "status": "recovery_required",
            "session_id": session_id,
        }),
        "{}",
        lease.body
    );
    server.stop();

    std::fs::create_dir_all(&archive).unwrap();
    std::fs::rename(&run, archive.join(session_id)).unwrap();
    let mut recovered = Server::start(&workspace, cli);
    let lease = recovered.request("GET", "/api/trial-workspace", None);
    assert_eq!(
        lease.json(),
        serde_json::json!({ "status": "idle" }),
        "{}",
        lease.body
    );
    recovered.stop();
}

#[cfg(unix)]
#[test]
fn check_again_requires_trial_token_and_origin_without_writing() {
    let temp = tempfile::tempdir().unwrap();
    let (mut server, id, workspace, _) = directive_gate3_fixture(&temp, "    :", &[]);
    let run_root = runs_dir(&workspace).join(&id);
    let before = tree_bytes(&run_root);
    let unauthorized = server.request_without_access(
        "POST",
        &format!("/api/sessions/{id}/directives/check-again"),
        Some(&serde_json::json!({})),
    );
    assert_eq!(unauthorized.status, 401, "{}", unauthorized.body);
    assert_eq!(tree_bytes(&run_root), before);
    let forbidden = server.request_with_access(
        "POST",
        &format!("/api/sessions/{id}/directives/check-again"),
        Some(&serde_json::json!({})),
        Some(TEST_TRIAL_TOKEN),
        Some("https://attacker.invalid"),
    );
    assert_eq!(forbidden.status, 403, "{}", forbidden.body);
    assert_eq!(tree_bytes(&run_root), before);
    server.stop();
}

#[cfg(unix)]
#[test]
fn malformed_session_events_return_a_dedicated_error_code() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp.path().join("terminal-commandagent");
    write_terminal_cli(&cli);
    let mut server = Server::start(&workspace, &cli);

    let spec = session_spec();
    let proposal = server.request("POST", "/api/session-proposals", Some(&spec));
    assert_eq!(proposal.status, 200, "{}", proposal.body);
    let mut confirmed = spec;
    confirmed["confirmation_hash"] = proposal.json()["card_hash"].clone();
    let created = server.request("POST", "/api/sessions", Some(&confirmed));
    assert_eq!(created.status, 202, "{}", created.body);
    let id = created.json()["id"].as_str().unwrap().to_string();

    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);

    let events_path = runs_dir(&workspace).join(&id).join("events.jsonl");
    std::fs::write(events_path, "not-json\n").unwrap();
    let response = server.request("GET", &format!("/api/sessions/{id}"), None);
    assert_eq!(response.status, 500, "{}", response.body);
    assert_error(
        &response,
        "trial_session_events_invalid",
        "expected ident at line 1 column 2",
    );
    server.stop();
}

#[cfg(unix)]
#[test]
fn session_index_requires_authentication_tracks_directories_and_caps_results() {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut server = Server::start(
        &workspace,
        std::path::Path::new(env!("CARGO_BIN_EXE_commandagent")),
    );

    let unauthorized = server.request_without_access("GET", "/api/sessions", None);
    assert_eq!(unauthorized.status, 401, "{}", unauthorized.body);
    let empty = server.request("GET", "/api/sessions", None);
    assert_eq!(empty.status, 200, "{}", empty.body);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&empty.body).unwrap(),
        serde_json::json!({ "sessions": [], "lease": { "status": "idle" } })
    );

    let runs_root = workspace.join(".anvil/runs");
    let outside_events = workspace.join("outside-events.jsonl");
    std::fs::write(
        &outside_events,
        "{\"event\":\"tui_command_stop\",\"status\":\"completed\"}\n",
    )
    .unwrap();
    let mut ids = Vec::new();
    for value in 1..=102u128 {
        let id = uuid::Uuid::from_u128(value).to_string();
        let run_root = runs_root.join(&id);
        let confirmations = run_root.join("state/boundary-confirmations");
        std::fs::create_dir_all(&confirmations).unwrap();
        std::fs::write(confirmations.join("fixture.json"), "{}\n").unwrap();
        match value {
            97 => symlink(&outside_events, run_root.join("events.jsonl")).unwrap(),
            98 => std::fs::write(
                run_root.join("events.jsonl"),
                "{\"event\":\"tui_command_stop\",\"status\":\"failed\",\"ok\":false,\"stop_reason\":\"release_gate_failed\",\"release_gate_reasons\":[\"browser_not_ready\"],\"browser_readiness_status\":\"failed\",\"browser_readiness_reasons\":[\"route returned 500\"],\"browser_readiness_evidence_path\":\".commandagent/evidence/browser-readiness.json\"}\n{\"event\":\"run_stop\",\"status\":\"completed\",\"ok\":true}\n",
            )
            .unwrap(),
            99 => std::fs::write(run_root.join("events.jsonl"), "not-json\n").unwrap(),
            100 => std::fs::write(
                run_root.join("events.jsonl"),
                "{\"event\":\"tui_command_stop\",\"status\":\"completed\",\"ok\":true,\"assurance_level\":\"full\",\"final_acceptance_status\":\"full_success\"}\n",
            )
            .unwrap(),
            101 => std::fs::write(
                run_root.join("events.jsonl"),
                "{\"event\":\"ultra_phase_started\"}\n",
            )
            .unwrap(),
            _ => {}
        }
        ids.push(id);
    }
    let unrelated = runs_root.join("not-a-session/state/boundary-confirmations");
    std::fs::create_dir_all(&unrelated).unwrap();
    std::fs::write(unrelated.join("fixture.json"), "{}\n").unwrap();

    let populated = server.request("GET", "/api/sessions", None);
    assert_eq!(populated.status, 200, "{}", populated.body);
    let populated: serde_json::Value = serde_json::from_str(&populated.body).unwrap();
    let sessions = populated["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 100);
    assert_eq!(populated["lease"], serde_json::json!({ "status": "idle" }));
    for (id, gate, status) in [
        (&ids[96], serde_json::Value::Null, "unreadable"),
        (&ids[97], serde_json::json!("gate_4"), "failed"),
        (&ids[98], serde_json::Value::Null, "unreadable"),
        (&ids[99], serde_json::json!("gate_3"), "completed"),
        (&ids[100], serde_json::json!("gate_2"), "running"),
        (&ids[101], serde_json::json!("gate_2"), "starting"),
    ] {
        let summary = sessions
            .iter()
            .find(|session| session["id"] == id.as_str())
            .unwrap_or_else(|| panic!("missing session {id}: {sessions:?}"));
        assert_eq!(summary["gate"], gate);
        assert_eq!(summary["status"], status);
        assert!(summary["profile"].is_null());
        assert!(summary["intent"].is_null());
        assert!(summary["started_epoch_seconds"].as_u64().unwrap() > 0);
        assert!(summary["modified_epoch_seconds"].as_u64().unwrap() > 0);
        if id == &ids[97] {
            assert_eq!(
                summary["failure_diagnostics"]["stop_reason"],
                "release_gate_failed"
            );
            assert_eq!(
                summary["failure_diagnostics"]["release_gate_reasons"],
                serde_json::json!(["browser_not_ready"])
            );
            assert_eq!(
                summary["failure_diagnostics"]["probe_findings"][0]["name"],
                "browser_readiness"
            );
        }
    }

    std::fs::remove_dir_all(runs_root.join(&ids[101])).unwrap();
    let after_removal = server.request("GET", "/api/sessions", None);
    assert_eq!(after_removal.status, 200, "{}", after_removal.body);
    let after_removal: serde_json::Value = serde_json::from_str(&after_removal.body).unwrap();
    assert!(
        after_removal["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|session| session["id"] != ids[101])
    );
    server.stop();
}

#[cfg(unix)]
#[test]
fn check_again_route_is_not_captured_by_the_directive_hash_route() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut server = Server::start(
        &workspace,
        std::path::Path::new(env!("CARGO_BIN_EXE_commandagent")),
    );
    let id = uuid::Uuid::from_u128(9001).to_string();
    let response = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives/check-again"),
        Some(&serde_json::json!({"unexpected": true})),
    );
    assert_eq!(response.status, 422, "{}", response.body);
    assert_eq!(response.json()["code"], "trial_request_invalid");
    server.stop();
}

#[cfg(unix)]
#[test]
fn session_index_reports_each_run_segment_after_a_follow_up() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut server = Server::start(
        &workspace,
        std::path::Path::new(env!("CARGO_BIN_EXE_commandagent")),
    );
    let runs_root = runs_dir(&workspace);
    let full_stop = "{\"event\":\"tui_command_stop\",\"ok\":true,\"status\":\"completed\",\"assurance_level\":\"full\",\"final_acceptance_status\":\"full_success\",\"effective_profile\":\"python-cli\"}\n";
    let run_start = "{\"event\":\"run_start\",\"occurred_at_epoch_ms\":1000}\n";
    let continuation_started =
        "{\"event\":\"human_directive_continuation_started\",\"directive_round\":1}\n";
    let failed_stop = "{\"event\":\"tui_command_stop\",\"ok\":false,\"status\":\"failed\",\"stop_reason\":\"planner_error: UltraPlan must have 2-8 phases\",\"effective_profile\":\"python-cli\"}\n";
    let failed_without_stop = "{\"event\":\"plan_step_failed\",\"ok\":false,\"terminal_status\":\"failed\",\"outcome\":\"verification_failed\"}\n";
    let run_stop_without_tui_stop = "{\"event\":\"run_stop\",\"ok\":false,\"status\":\"failed\"}\n";
    let extracted_error_without_stop =
        "{\"event\":\"compile_error_extraction\",\"status\":\"extracted\"}\n";
    let fixtures = [
        ("single", full_stop.to_string()),
        (
            "follow-up-failed",
            format!("{full_stop}{continuation_started}{failed_stop}"),
        ),
        (
            "follow-up-failed-without-stop",
            format!("{full_stop}{continuation_started}{failed_without_stop}"),
        ),
        (
            "follow-up-run-stop-without-tui-stop",
            format!("{full_stop}{continuation_started}{run_stop_without_tui_stop}"),
        ),
        (
            "follow-up-extracted-error-without-stop",
            format!("{full_stop}{continuation_started}{extracted_error_without_stop}"),
        ),
        ("recovery-run-start", format!("{full_stop}{run_start}")),
    ];
    let mut ids = Vec::new();
    for (name, events) in fixtures {
        let id = uuid::Uuid::from_u128(1000 + ids.len() as u128).to_string();
        let run_root = runs_root.join(&id);
        let confirmations = run_root.join("state/boundary-confirmations");
        std::fs::create_dir_all(&confirmations).unwrap();
        std::fs::write(confirmations.join("fixture.json"), "{}\n").unwrap();
        std::fs::write(run_root.join("events.jsonl"), events).unwrap();
        ids.push((name, id));
    }

    let response = server.request("GET", "/api/sessions", None);
    assert_eq!(response.status, 200, "{}", response.body);
    let response: serde_json::Value = serde_json::from_str(&response.body).unwrap();
    let sessions = response["sessions"].as_array().unwrap();
    let summary = |name: &str| {
        let (_, id) = ids
            .iter()
            .find(|(candidate, _)| *candidate == name)
            .unwrap();
        sessions
            .iter()
            .find(|session| session["id"] == id.as_str())
            .unwrap_or_else(|| panic!("missing session {name}"))
    };

    let single = summary("single");
    assert_eq!(single["gate"], "gate_3");
    assert_eq!(single["status"], "completed");
    assert_eq!(
        single["segments"],
        serde_json::json!([{ "gate": "gate_3", "status": "completed" }])
    );

    let failed = summary("follow-up-failed");
    assert_eq!(failed["gate"], "gate_4");
    assert_eq!(failed["status"], "failed");
    assert_eq!(
        failed["segments"],
        serde_json::json!([
            { "gate": "gate_3", "status": "completed" },
            { "gate": "gate_4", "status": "failed" }
        ])
    );

    for name in [
        "follow-up-failed-without-stop",
        "follow-up-run-stop-without-tui-stop",
    ] {
        let summary = summary(name);
        assert_eq!(summary["gate"], "gate_2", "{name}");
        assert_eq!(summary["status"], "running", "{name}");
        assert_eq!(
            summary["segments"],
            serde_json::json!([
                { "gate": "gate_3", "status": "completed" },
                { "gate": "gate_4", "status": "failed" }
            ]),
            "{name}"
        );
    }

    let extracted = summary("follow-up-extracted-error-without-stop");
    assert_eq!(extracted["gate"], "gate_2");
    assert_eq!(extracted["status"], "running");
    assert_eq!(
        extracted["segments"],
        serde_json::json!([
            { "gate": "gate_3", "status": "completed" },
            { "gate": "gate_2", "status": "running" }
        ])
    );

    let recovery = summary("recovery-run-start");
    assert_eq!(recovery["gate"], "gate_2");
    assert_eq!(recovery["status"], "running");
    assert_eq!(
        recovery["segments"],
        serde_json::json!([
            { "gate": "gate_3", "status": "completed" },
            { "gate": "gate_2", "status": "running" }
        ])
    );
    server.stop();
}

#[cfg(unix)]
#[test]
fn session_index_keeps_a_running_follow_up_at_running_with_mid_segment_failure_events() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp.path().join("running-follow-up-commandagent");
    let script = r#"#!/bin/sh
if [ "${1-}" = "--version" ]; then printf 'commandagent 0.1.0 test\n'; exit 0; fi
printf '%s\n' \
  '{"event":"tui_command_stop","ok":true,"status":"completed","assurance_level":"full","final_acceptance_status":"full_success","effective_profile":"python-cli"}' \
  '{"event":"human_directive_continuation_started","directive_round":1}' \
  '{"event":"plan_step_failed","ok":false,"terminal_status":"failed","outcome":"verification_failed"}' \
  '{"event":"ultra_phase_start","phase_id":"confirm-regressions"}' > "$COMMANDAGENT_EVAL_EVENTS"
trap 'printf "%s\n" "{\"event\":\"tui_command_stop\",\"ok\":false,\"status\":\"interrupted\",\"effective_profile\":\"python-cli\",\"assurance_level\":\"none\",\"stop_reason\":\"interrupted by user\"}" >> "$COMMANDAGENT_EVAL_EVENTS"; kill "$child" 2>/dev/null; wait "$child" 2>/dev/null; exit 130' INT
tail -f /dev/null &
child=$!
wait "$child"
"#;
    exec_fixture::stage(&cli, Some(script), "755");
    let mut server = Server::start(&workspace, &cli);
    let created = launch_fixture_session(&server);
    let id = created["id"].as_str().unwrap().to_string();
    let generation = created["process_generation"].as_str().unwrap().to_string();
    let events_path = runs_dir(&workspace).join(&id).join("events.jsonl");
    wait_for_event(
        &events_path,
        "ultra_phase_start",
        DELEGATED_ARTIFACT_TIMEOUT,
    );

    let response = server.request("GET", "/api/sessions", None);
    assert_eq!(response.status, 200, "{}", response.body);
    let response: serde_json::Value = serde_json::from_str(&response.body).unwrap();
    assert_eq!(
        response["lease"],
        serde_json::json!({ "status": "running", "session_id": id })
    );
    let sessions = response["sessions"].as_array().unwrap();
    let session = sessions
        .iter()
        .find(|session| session["id"] == id.as_str())
        .expect("running follow-up session");
    assert_eq!(session["gate"], "gate_2");
    assert_eq!(session["status"], "running");
    assert_eq!(
        session["segments"],
        serde_json::json!([
            { "gate": "gate_3", "status": "completed" },
            { "gate": "gate_2", "status": "running" }
        ])
    );

    let accepted = server.request(
        "POST",
        &format!("/api/sessions/{id}/stop"),
        Some(&serde_json::json!({ "generation": generation })),
    );
    assert_eq!(accepted.status, 202, "{}", accepted.body);
    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);
    server.stop();
}

#[cfg(unix)]
#[test]
fn recovery_run_start_shows_a_running_phase_segment_and_generation_bound_etag() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp.path().join("recovery-run-start-commandagent");
    let script = r#"#!/bin/sh
if [ "${1-}" = "--version" ]; then printf 'commandagent 0.1.0 test\n'; exit 0; fi
printf '%s\n' \
  '{"event":"ultra_phase_start","phase_id":"initial","phase_index":1,"total_phases":1,"occurred_at_epoch_ms":1000}' \
  '{"event":"ultra_phase_complete","phase_id":"initial","phase_index":1,"total_phases":1,"stage":"complete","occurred_at_epoch_ms":2000}' \
  '{"event":"tui_command_stop","ok":true,"status":"completed","assurance_level":"full","final_acceptance_status":"full_success","effective_profile":"python-cli","occurred_at_epoch_ms":3000}' \
  '{"event":"run_start","occurred_at_epoch_ms":10000}' \
  '{"event":"ultra_phase_start","phase_id":"recovery-phase","phase_index":1,"total_phases":2,"occurred_at_epoch_ms":10001}' > "$COMMANDAGENT_EVAL_EVENTS"
trap 'printf "%s\n" "{\"event\":\"tui_command_stop\",\"ok\":false,\"status\":\"interrupted\",\"effective_profile\":\"python-cli\",\"assurance_level\":\"none\",\"stop_reason\":\"interrupted by user\"}" >> "$COMMANDAGENT_EVAL_EVENTS"; kill "$child" 2>/dev/null; wait "$child" 2>/dev/null; exit 130' INT
tail -f /dev/null &
child=$!
wait "$child"
"#;
    exec_fixture::stage(&cli, Some(script), "755");
    let mut server = Server::start(&workspace, &cli);
    let created = launch_fixture_session(&server);
    let id = created["id"].as_str().unwrap().to_string();
    let generation = created["process_generation"].as_str().unwrap().to_string();
    let run_root = runs_dir(&workspace).join(&id);
    let events_path = run_root.join("events.jsonl");
    wait_for_event(
        &events_path,
        "ultra_phase_start",
        DELEGATED_ARTIFACT_TIMEOUT,
    );

    let manual_root = run_root.join("state/boundary-recovery-run-confirmations");
    std::fs::create_dir_all(&manual_root).unwrap();
    std::fs::write(manual_root.join("confirmed.json"), "{}\n").unwrap();

    let index = server.request("GET", "/api/sessions", None);
    assert_eq!(index.status, 200, "{}", index.body);
    let index: serde_json::Value = serde_json::from_str(&index.body).unwrap();
    assert_eq!(
        index["lease"],
        serde_json::json!({ "status": "running", "session_id": id })
    );
    let sessions = index["sessions"].as_array().unwrap();
    let summary = sessions
        .iter()
        .find(|session| session["id"] == id.as_str())
        .expect("running recovery session");
    assert_eq!(summary["gate"], "gate_2");
    assert_eq!(summary["status"], "running");
    assert_eq!(
        summary["segments"],
        serde_json::json!([
            { "gate": "gate_3", "status": "completed" },
            { "gate": "gate_2", "status": "running" }
        ])
    );

    let status = server.request("GET", &format!("/api/sessions/{id}"), None);
    assert_eq!(status.status, 200, "{}", status.body);
    let etag = status.header("etag").unwrap().to_string();
    assert!(etag.contains(&generation), "{etag}");
    let status_json = status.json();
    assert_eq!(status_json["process_generation"], generation);
    assert_eq!(status_json["gate"], "gate_2");
    assert_eq!(status_json["status"], "running");
    assert_eq!(status_json["phases"].as_array().unwrap().len(), 1);
    assert_eq!(status_json["phases"][0]["id"], "recovery-phase");
    assert_eq!(status_json["phases"][0]["status"], "running");
    assert!(status_json["wall_duration_ms"].is_null());
    assert!(status_json["total_processing_duration_ms"].is_null());
    assert_eq!(status_json["recovery_manual_run"]["count"], 1);

    let stopped = server.request(
        "POST",
        &format!("/api/sessions/{id}/stop"),
        Some(&serde_json::json!({ "generation": generation })),
    );
    assert_eq!(stopped.status, 202, "{}", stopped.body);
    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);
    server.stop();
}

#[cfg(unix)]
#[test]
fn failed_session_projects_exact_interval_and_reads_only_current_recovery_documents() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp.path().join("failure-projection-commandagent");
    write_failure_projection_cli(&cli);
    let mut server = Server::start(&workspace, &cli);

    let spec = session_spec();
    let proposal = server.request("POST", "/api/session-proposals", Some(&spec));
    assert_eq!(proposal.status, 200, "{}", proposal.body);
    let mut confirmed = spec;
    confirmed["confirmation_hash"] = proposal.json()["card_hash"].clone();
    let created = server.request("POST", "/api/sessions", Some(&confirmed));
    assert_eq!(created.status, 202, "{}", created.body);
    let id = created.json()["id"].as_str().unwrap().to_string();
    let events_path = runs_dir(&workspace).join(&id).join("events.jsonl");
    let failure_fixture =
        include_str!("corpus/apps/issue377-gui-failure-explanations/fixtures/failure.jsonl");
    let events = gui_wait::wait_for_file_content(
        &gui_wait::SystemClock::new(),
        &events_path,
        &format!(
            "the failure projection fixture in {}",
            events_path.display()
        ),
        DELEGATED_ARTIFACT_TIMEOUT,
        |contents| contents == failure_fixture,
    );
    assert_eq!(events, failure_fixture);

    gui_wait::wait_for(
        &gui_wait::SystemClock::new(),
        "the session failure explanation to project the current events",
        SESSION_STATE_TIMEOUT,
        || {
            let status = server.request("GET", &format!("/api/sessions/{id}"), None);
            if status.status != 200 {
                return gui_wait::Poll::Failed(format!(
                    "the session probe failed with status {}",
                    status.status
                ));
            }
            let projection = status.json()["failure_explanation"]["projection_status"].clone();
            if projection == "supported" {
                gui_wait::Poll::Ready(())
            } else {
                gui_wait::Poll::Pending(format!(
                    "the failure explanation projection_status is {projection}"
                ))
            }
        },
    );

    let failed = server.request("GET", &format!("/api/sessions/{id}"), None);
    assert_eq!(failed.status, 200, "{}", failed.body);
    let failed = failed.json();
    let explanation = &failed["failure_explanation"];
    assert_eq!(explanation["projection_status"], "supported");
    assert_eq!(explanation["category"], "verification");
    assert_eq!(explanation["location"]["interval_index"], 1);
    assert_eq!(
        explanation["location"]["plan_execution_id"]["value"],
        "final-plan-execution"
    );
    assert_eq!(
        explanation["location"]["step"]["execution_id"]["value"],
        "build-step-execution"
    );
    assert_eq!(
        explanation["location"]["step"]["id"]["value"],
        "verify-build"
    );
    assert_eq!(explanation["evidence"]["command"]["value"], "npm run build");
    assert_eq!(explanation["evidence"]["exit_code"], 1);
    assert_eq!(explanation["progress"]["completed_phases"], 1);
    assert_eq!(explanation["progress"]["completed_tasks"], 1);
    assert_eq!(explanation["progress"]["workspace_state"], "available");
    assert_eq!(
        explanation["recovery"]["repair_prompt_path"]["value"],
        ".anvil/repairs/repair-build.md"
    );
    assert_eq!(
        explanation["recovery"]["recovery_plan_path"]["value"],
        ".anvil/plans/recovery-build.yaml"
    );
    assert_eq!(explanation["recovery"]["continuation_eligible"], true);

    let unauthorized = server.request_without_access(
        "GET",
        &format!("/api/sessions/{id}/recovery-document?path=.anvil%2Frepairs%2Frepair-build.md"),
        None,
    );
    assert_eq!(unauthorized.status, 401, "{}", unauthorized.body);
    let repair = server.request(
        "GET",
        &format!("/api/sessions/{id}/recovery-document?path=.anvil%2Frepairs%2Frepair-build.md"),
        None,
    );
    assert_eq!(repair.status, 200, "{}", repair.body);
    assert_eq!(repair.header("cache-control"), Some("private, no-store"));
    assert_eq!(
        repair.json()["content"],
        "Repair the typed build failure.\n"
    );
    let plan = server.request(
        "GET",
        &format!("/api/sessions/{id}/recovery-document?path=.anvil%2Fplans%2Frecovery-build.yaml"),
        None,
    );
    assert_eq!(plan.status, 200, "{}", plan.body);
    assert!(
        plan.json()["content"]
            .as_str()
            .unwrap()
            .contains("Recovery Plan")
    );
    let unrelated = server.request(
        "GET",
        &format!("/api/sessions/{id}/recovery-document?path=unrelated.md"),
        None,
    );
    assert_eq!(unrelated.status, 404, "{}", unrelated.body);
    let mutation = server.request(
        "POST",
        &format!("/api/sessions/{id}/recovery-document?path=.anvil%2Frepairs%2Frepair-build.md"),
        None,
    );
    assert_eq!(mutation.status, 405, "{}", mutation.body);

    std::fs::write(
        &events_path,
        include_str!(
            "corpus/apps/issue377-gui-failure-explanations/fixtures/continuation-success.jsonl"
        ),
    )
    .unwrap();
    let continued = server.request("GET", &format!("/api/sessions/{id}"), None);
    assert_eq!(continued.status, 200, "{}", continued.body);
    assert!(continued.json()["failure_explanation"].is_null());

    std::fs::write(
        &events_path,
        include_str!("corpus/apps/issue377-gui-failure-explanations/fixtures/legacy.jsonl"),
    )
    .unwrap();
    let legacy = server.request("GET", &format!("/api/sessions/{id}"), None);
    assert_eq!(legacy.status, 200, "{}", legacy.body);
    let legacy = legacy.json();
    assert_eq!(
        legacy["failure_explanation"]["projection_status"],
        "fallback"
    );
    assert_eq!(legacy["failure_explanation"]["category"], "unknown");
    assert_eq!(
        legacy["failure_explanation"]["location"]["interval_index"],
        1
    );
    server.stop();
}

#[cfg(unix)]
#[test]
fn recovery_documents_are_readable_when_trial_token_auth_is_off() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp.path().join("failure-projection-commandagent");
    write_failure_projection_cli(&cli);
    let mut server = Server::start_without_trial_token(&workspace, &cli);
    let origin = format!("http://127.0.0.1:{}", server.port);

    let spec = session_spec();
    let proposal = server.request_with_access(
        "POST",
        "/api/session-proposals",
        Some(&spec),
        None,
        Some(&origin),
    );
    assert_eq!(proposal.status, 200, "{}", proposal.body);
    let mut confirmed = spec;
    confirmed["confirmation_hash"] = proposal.json()["card_hash"].clone();
    let created = server.request_with_access(
        "POST",
        "/api/sessions",
        Some(&confirmed),
        None,
        Some(&origin),
    );
    assert_eq!(created.status, 202, "{}", created.body);
    let id = created.json()["id"].as_str().unwrap().to_string();
    let events_path = runs_dir(&workspace).join(&id).join("events.jsonl");
    let failure_fixture =
        include_str!("corpus/apps/issue377-gui-failure-explanations/fixtures/failure.jsonl");
    let events = gui_wait::wait_for_file_content(
        &gui_wait::SystemClock::new(),
        &events_path,
        &format!(
            "the failure projection fixture in {}",
            events_path.display()
        ),
        DELEGATED_ARTIFACT_TIMEOUT,
        |contents| contents == failure_fixture,
    );
    assert_eq!(events, failure_fixture);

    for (path, expected) in [
        (
            ".anvil%2Frepairs%2Frepair-build.md",
            "Repair the typed build failure.",
        ),
        (".anvil%2Fplans%2Frecovery-build.yaml", "Recovery Plan"),
    ] {
        let document = server.request_without_access(
            "GET",
            &format!("/api/sessions/{id}/recovery-document?path={path}"),
            None,
        );
        assert_eq!(document.status, 200, "{}", document.body);
        assert_eq!(document.header("cache-control"), Some("private, no-store"));
        assert!(
            document.json()["content"]
                .as_str()
                .unwrap()
                .contains(expected),
            "{}",
            document.body
        );
    }

    server.stop();
}

#[cfg(unix)]
#[test]
fn confirmed_session_delegates_with_cli_event_bytes_unchanged() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(workspace.join("cli")).unwrap();
    std::fs::write(workspace.join("cli/main.py"), "print('fixture')\n").unwrap();
    let cli = temp.path().join("fake-commandagent");
    let fixture = include_str!("fixtures/gui_cli_events.jsonl").replace('\'', "'\\''");
    let script = format!(
        "#!/bin/sh\n\
env | sort > \"${{COMMANDAGENT_EVAL_EVENTS%/*}}/delegated-env.txt\"\n\
pwd -P > \"${{COMMANDAGENT_EVAL_EVENTS%/*}}/delegated-cwd.txt\"\n\
printf '%s\\n' \"$@\" > \"${{COMMANDAGENT_EVAL_EVENTS%/*}}/delegated-args.txt\"\n\
setup() {{\n\
  mkdir -p .commandagent\n\
  printf '%s\\n' '{{\"required_paths\":[],\"verify_commands\":[\"python3 verify_cli.py\"],\"goal\":\"fixture\"}}' > .commandagent/test-contract.json\n\
  printf '%s\\n' 'print(\"ok\")' > verify_cli.py\n\
  printf '%s\\n' '{{\"event\":\"plan_final_contract\",\"completion_contract_path\":\".commandagent/test-contract.json\",\"required_final_artifacts\":[],\"completion_contract_generated\":true}}' > \"$COMMANDAGENT_EVAL_EVENTS\"\n\
}}\n\
case \" $* \" in\n\
  *\" --run-ultra-plan \"*) sleep 1; mkdir -p cli; printf '%s\\n' 'print(\"updated\")' > cli/main.py; printf '%s' '{fixture}' >> \"$COMMANDAGENT_EVAL_EVENTS\" ;;\n\
  *\" --ultra-plan-run \"*) sleep 1; setup; printf '%s' '{fixture}' >> \"$COMMANDAGENT_EVAL_EVENTS\" ;;\n\
  *) setup; printf '%s' '{fixture}' >> \"$COMMANDAGENT_EVAL_EVENTS\" ;;\n\
esac\n"
    );
    exec_fixture::stage(&cli, Some(&script), "755");

    let direct_events = temp.path().join("direct-events.jsonl");
    let mut direct_command = Command::new(&cli);
    direct_command
        .current_dir(temp.path())
        .env("COMMANDAGENT_EVAL_EVENTS", &direct_events);
    assert!(direct_command.status().unwrap().success());
    let direct_bytes = std::fs::read(&direct_events).unwrap();
    let runs_root =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/band-catalog");
    let mut server = Server::start_with_delegate_env_and_runs_root(
        &workspace,
        &cli,
        &[
            ("OPENAI_API_KEY", "allowlisted-provider-key"),
            ("COMMANDAGENT_PACK_DIRECTORY", "/tmp/untrusted-pack"),
            ("COMMANDAGENT_PACK_ID", "untrusted-pack"),
            ("COMMANDAGENT_PACK_VERSION", "9.9.9"),
            ("COMMANDAGENT_PACK_HASH", "sha256:untrusted"),
            (
                "COMMANDAGENT_TEST_UNRELATED_PARENT_SECRET",
                "must-not-cross",
            ),
        ],
        &runs_root,
    );
    let execution_root = workspace.canonicalize().unwrap();
    let execution_root_text = execution_root.to_string_lossy();
    let idle = server.request_without_access("GET", "/api/runtime-status", None);
    assert_eq!(idle.status, 200, "{}", idle.body);
    assert!(
        !idle.body.contains(execution_root_text.as_ref()),
        "{}",
        idle.body
    );
    let idle: serde_json::Value = serde_json::from_str(&idle.body).unwrap();
    assert_eq!(idle["trial_available"], true);
    assert_eq!(idle["trial_token_auth_enabled"], true);
    assert!(idle["session"].is_null());
    assert_eq!(
        idle["prerequisites"]["trial_authentication"]["status"],
        "action_required"
    );
    let spec = serde_json::json!({
        "goal": "Create a CLI --pattern filter command",
        "profile": "python-cli",
        "provider": "ollama",
        "model": "fixture-executor",
        "planner_provider": "ollama",
        "planner_model": "fixture-planner",
        "pack": "cli-assist@1.0.0"
    });

    let proposal = server.request("POST", "/api/session-proposals", Some(&spec));
    assert_eq!(proposal.status, 200, "{}", proposal.body);
    assert!(
        !proposal.body.contains(execution_root_text.as_ref()),
        "{}",
        proposal.body
    );
    let mut explicit_none = spec.clone();
    explicit_none["think"] = serde_json::Value::Null;
    let explicit_none_proposal =
        server.request("POST", "/api/session-proposals", Some(&explicit_none));
    assert_eq!(
        explicit_none_proposal.status, 200,
        "{}",
        explicit_none_proposal.body
    );
    assert_eq!(explicit_none_proposal.body, proposal.body);
    let proposal_json: serde_json::Value = serde_json::from_str(&proposal.body).unwrap();
    let card_hash = proposal_json["card_hash"].as_str().unwrap();
    assert_eq!(proposal_json["confirmation_required"], true);
    assert_eq!(
        proposal_json["identity"]["contract_checks"],
        serde_json::json!(["C1", "C2", "C3", "C4"])
    );
    assert_eq!(
        proposal_json["identity"]["pack"],
        serde_json::json!({
            "selection": "pinned",
            "id": "cli-assist",
            "version": "1.0.0",
            "hash": ADMITTED_PACKS[0].hash,
            "point": "cli-validation",
            "source": "admitted"
        })
    );
    let card_markdown = proposal_json["card_markdown"].as_str().unwrap();
    for expected in [
        "# Gate 1 — 実行前の確認",
        "C1 — 実行動作",
        "C2 — ヘルプの正確さ",
        "C3 — 出力の正確さ",
        "C4 — 再現性",
        "追加の検証パック: cli-assist@1.0.0",
        "検証パックの供給元: 承認済み",
        card_hash,
    ] {
        assert!(card_markdown.contains(expected), "{card_markdown}");
    }
    assert!(!card_markdown.contains("/confirm"), "{card_markdown}");
    assert!(
        !card_markdown.contains("計画プリセット: profile"),
        "{card_markdown}"
    );
    assert!(
        card_markdown.contains("プリセット: profile 既定（選択したプロファイルの標準設定）"),
        "{card_markdown}"
    );
    assert_eq!(proposal_json["price"]["duration_n"], 3);
    assert_eq!(proposal_json["price"]["cost_n"], 0);
    assert_eq!(proposal_json["identity"]["workspace"], "<execution-root>");
    assert!(
        card_markdown.contains("<execution-root>"),
        "{card_markdown}"
    );

    let unauthorized = server.request_without_access("POST", "/api/session-proposals", Some(&spec));
    assert_eq!(unauthorized.status, 401, "{}", unauthorized.body);
    assert_error(
        &unauthorized,
        "trial_token_invalid",
        "a valid GUI trial bearer token is required",
    );
    let forbidden_origin = server.request_with_access(
        "POST",
        "/api/session-proposals",
        Some(&spec),
        Some(TEST_TRIAL_TOKEN),
        Some("https://attacker.invalid"),
    );
    assert_eq!(forbidden_origin.status, 403, "{}", forbidden_origin.body);
    assert_error(
        &forbidden_origin,
        "trial_origin_not_allowed",
        "trial request origin is not allowed",
    );

    let denied = server.request("POST", "/api/sessions", Some(&spec));
    assert_eq!(denied.status, 428, "{}", denied.body);
    assert_error(
        &denied,
        "trial_confirmation_required",
        "Gate 1 confirmation_hash is required before dispatch",
    );

    let mut changed_pack = spec.clone();
    changed_pack["pack"] = serde_json::json!("cli-assist@1.1.0");
    let changed_proposal = server.request("POST", "/api/session-proposals", Some(&changed_pack));
    assert_eq!(changed_proposal.status, 200, "{}", changed_proposal.body);
    let changed_hash = changed_proposal.json()["card_hash"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(changed_hash, card_hash);
    let mut stale_confirmation = changed_pack;
    stale_confirmation["confirmation_hash"] = serde_json::json!(card_hash);
    let stale = server.request("POST", "/api/sessions", Some(&stale_confirmation));
    assert_eq!(stale.status, 412, "{}", stale.body);
    assert_error(
        &stale,
        "trial_confirmation_stale",
        "Gate 1 card changed; request and confirm the current card",
    );

    let mut confirmed = spec.clone();
    confirmed["confirmation_hash"] = serde_json::Value::String(card_hash.to_string());
    let created = server.request("POST", "/api/sessions", Some(&confirmed));
    assert_eq!(created.status, 202, "{}", created.body);
    assert!(
        !created.body.contains(execution_root_text.as_ref()),
        "{}",
        created.body
    );
    let created_json: serde_json::Value = serde_json::from_str(&created.body).unwrap();
    let id = created_json["id"].as_str().unwrap();
    let started_epoch_seconds = created_json["started_epoch_seconds"].as_u64().unwrap();
    assert!(started_epoch_seconds > 0);
    let delegated_events = runs_dir(&workspace).join(id).join("events.jsonl");

    let running = server.request_without_access("GET", "/api/runtime-status", None);
    assert_eq!(running.status, 200, "{}", running.body);
    let running: serde_json::Value = serde_json::from_str(&running.body).unwrap();
    assert_eq!(running["trial_available"], true);
    assert_eq!(running["session"]["id"], id);
    assert_eq!(running["session"]["state"], "running");

    let competing = server.request("POST", "/api/sessions", Some(&confirmed));
    assert_eq!(competing.status, 409, "{}", competing.body);
    assert_error(
        &competing,
        "trial_workspace_running",
        &format!("trial workspace is already running session {id}"),
    );

    let index = server.request("GET", "/api/sessions", None);
    assert_eq!(index.status, 200, "{}", index.body);
    assert!(
        !index.body.contains(execution_root_text.as_ref()),
        "{}",
        index.body
    );
    let index: serde_json::Value = serde_json::from_str(&index.body).unwrap();
    assert_eq!(index["lease"]["status"], "running");
    assert_eq!(index["lease"]["session_id"], id);
    let sessions = index["sessions"].as_array().unwrap();
    assert_eq!(sessions.first().unwrap()["id"], id);
    assert_eq!(sessions.first().unwrap()["gate"], "gate_2");
    assert_eq!(sessions.first().unwrap()["profile"], "python-cli");
    assert_eq!(sessions.first().unwrap()["intent"], "create");
    assert_eq!(
        sessions.first().unwrap()["pack"],
        serde_json::json!({
            "id": "cli-assist",
            "version": "1.0.0",
            "hash": ADMITTED_PACKS[0].hash,
            "source": "admitted",
            "source_label": "承認済み"
        })
    );
    assert!(
        sessions.first().unwrap()["started_epoch_seconds"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert!(
        sessions.first().unwrap()["modified_epoch_seconds"]
            .as_u64()
            .unwrap()
            > 0
    );

    gui_wait::wait_for(
        &gui_wait::SystemClock::new(),
        &format!("the delegated events to match {}", direct_events.display()),
        DELEGATED_ARTIFACT_TIMEOUT,
        || match std::fs::read(&delegated_events) {
            Ok(bytes) if bytes.as_slice() == direct_bytes.as_slice() => gui_wait::Poll::Ready(()),
            Ok(bytes) => gui_wait::Poll::Pending(format!(
                "{} differs from the direct CLI bytes ({} vs {} bytes)",
                delegated_events.display(),
                bytes.len(),
                direct_bytes.len()
            )),
            Err(error) => gui_wait::Poll::Pending(format!(
                "{} is not readable yet: {error}",
                delegated_events.display()
            )),
        },
    );
    assert_eq!(std::fs::read(&delegated_events).unwrap(), direct_bytes);
    let delegated_env =
        std::fs::read_to_string(delegated_events.parent().unwrap().join("delegated-env.txt"))
            .unwrap();
    assert!(delegated_env.contains("PATH="), "{delegated_env}");
    assert!(
        delegated_env.contains("OPENAI_API_KEY=allowlisted-provider-key"),
        "{delegated_env}"
    );
    for expected in [
        "COMMANDAGENT_PACK_ID=cli-assist".to_string(),
        "COMMANDAGENT_PACK_VERSION=1.0.0".to_string(),
        format!("COMMANDAGENT_PACK_HASH={}", ADMITTED_PACKS[0].hash),
        "COMMANDAGENT_PACK_DIRECTORY=".to_string(),
    ] {
        assert!(delegated_env.contains(&expected), "{delegated_env}");
    }
    for forbidden in [
        "COMMANDAGENT_PACK_ID=untrusted-pack",
        "COMMANDAGENT_PACK_VERSION=9.9.9",
        "COMMANDAGENT_PACK_HASH=sha256:untrusted",
        "COMMANDAGENT_PACK_DIRECTORY=/tmp/untrusted-pack",
        "COMMANDAGENT_TEST_UNRELATED_PARENT_SECRET",
        "GUI_TRIAL_TOKEN=",
    ] {
        assert!(
            !delegated_env.contains(forbidden),
            "delegated environment contains {forbidden}: {delegated_env}"
        );
    }
    let delegated_args = std::fs::read_to_string(
        delegated_events
            .parent()
            .unwrap()
            .join("delegated-args.txt"),
    )
    .unwrap();
    let delegated_args = delegated_args.lines().collect::<Vec<_>>();
    let session_workspace = workspace.join("sessions").join(id).canonicalize().unwrap();
    assert_eq!(
        std::fs::read_to_string(delegated_events.parent().unwrap().join("delegated-cwd.txt"))
            .unwrap()
            .trim(),
        session_workspace.to_string_lossy()
    );
    assert!(!delegated_args.contains(&"--yes"), "{delegated_args:?}");
    assert!(
        delegated_args
            .iter()
            .all(|argument| !argument.starts_with("--think=")),
        "{delegated_args:?}"
    );
    for pair in [
        ["--allow", "read,write,bash:verify"],
        ["--ollama-host", "http://localhost:11434"],
        ["--lm-studio-host", "http://localhost:1234"],
    ] {
        assert!(
            delegated_args.windows(2).any(|arguments| arguments == pair),
            "missing {pair:?}: {delegated_args:?}"
        );
    }
    assert!(delegated_args.windows(2).any(|arguments| {
        arguments[0] == "--cwd" && arguments[1] == session_workspace.to_string_lossy()
    }));
    let session_paths = server.request("GET", &format!("/api/sessions/{id}/paths"), None);
    assert_eq!(session_paths.status, 200, "{}", session_paths.body);
    assert_eq!(
        session_paths.header("cache-control"),
        Some("private, no-store")
    );
    let session_paths = session_paths.json();
    let canonical_run_root = delegated_events.parent().unwrap().canonicalize().unwrap();
    assert_eq!(session_paths["id"], id);
    assert_eq!(
        session_paths["working_directory"],
        serde_json::json!({
            "path": session_workspace.to_string_lossy(),
            "state": "available"
        })
    );
    assert_eq!(
        session_paths["run_records"],
        serde_json::json!({
            "directory": canonical_run_root.to_string_lossy(),
            "events": canonical_run_root.join("events.jsonl").to_string_lossy(),
            "summary": canonical_run_root.join("summary.md").to_string_lossy()
        })
    );
    let confirmation_root = delegated_events
        .parent()
        .unwrap()
        .join("state/boundary-confirmations");
    let confirmation_path = std::fs::read_dir(confirmation_root)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let confirmation_record = std::fs::read_to_string(confirmation_path).unwrap();
    assert!(
        !confirmation_record.contains("\"think\""),
        "{confirmation_record}"
    );

    wait_for_session_gate(&server, id, "gate_3", SESSION_STATE_TIMEOUT);

    let status = server.request("GET", &format!("/api/sessions/{id}"), None);
    assert_eq!(status.status, 200, "{}", status.body);
    assert!(
        !status.body.contains(execution_root_text.as_ref()),
        "{}",
        status.body
    );
    assert_eq!(status.header("cache-control"), Some("private, no-cache"));
    let etag = status.header("etag").unwrap().to_string();
    assert!(etag.starts_with("W/\""), "{etag}");
    let status_json: serde_json::Value = serde_json::from_str(&status.body).unwrap();
    let status_keys = status_json
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        status_keys,
        std::collections::BTreeSet::from([
            "acceptance_sheet",
            "assurance",
            "assurance_reason",
            "average_duration_seconds",
            "event_count",
            "events_path",
            "failure_diagnostics",
            "failure_explanation",
            "gate",
            "id",
            "identity",
            "phases",
            "process_generation",
            "task_progress",
            "next_action",
            "recovery_auto_run",
            "recovery_manual_run",
            "recovery_plan",
            "section5",
            "started_epoch_seconds",
            "status",
            "stop_reason",
            "total_processing_duration_ms",
            "verdict",
            "wall_duration_ms",
        ])
    );
    assert_eq!(status_json["started_epoch_seconds"], started_epoch_seconds);
    assert_eq!(
        status_json["average_duration_seconds"],
        proposal_json["price"]["average_duration_seconds"]
    );
    assert_eq!(status_json["gate"], "gate_3");
    assert_eq!(status_json["verdict"], "full_success");
    assert!(status_json["assurance_reason"].is_null());
    assert_eq!(status_json["stop_reason"], "completed");
    assert!(status_json["next_action"].is_null());
    assert_eq!(status_json["recovery_auto_run"]["limit"], 0);
    assert_eq!(status_json["recovery_auto_run"]["used"], 0);
    assert_eq!(status_json["identity"]["request"], spec["goal"]);
    assert_eq!(status_json["identity"]["profile"], spec["profile"]);
    assert_eq!(status_json["identity"]["workspace"], "<execution-root>");
    assert_eq!(
        status_json["identity"]["pins"],
        serde_json::json!({
            "planner_provider": "ollama",
            "planner_model": "fixture-planner",
            "executor_provider": "ollama",
            "executor_model": "fixture-executor",
            "preset": "profile"
        })
    );
    assert_eq!(
        status_json["identity"]["pack"],
        proposal_json["identity"]["pack"]
    );
    assert_eq!(status_json["phases"][0]["status"], "completed");
    assert_eq!(status_json["task_progress"]["status"], "unsupported");
    assert_eq!(
        status_json["task_progress"]["executions"],
        serde_json::json!([])
    );
    assert!(
        status_json["acceptance_sheet"]
            .as_str()
            .unwrap()
            .contains("# D-3c acceptance sheet")
    );
    let acceptance_sheet = status_json["acceptance_sheet"].as_str().unwrap();
    assert!(acceptance_sheet.contains("Pack: cli-assist@1.0.0"));
    assert!(acceptance_sheet.contains("Pack source: 承認済み"));
    assert!(acceptance_sheet.contains("Workspace: <execution-root>"));
    assert!(acceptance_sheet.contains("Event stream: <execution-root>/.commandagent/runs/"));
    let unchanged = server.request_if_none_match(&format!("/api/sessions/{id}"), &etag);
    assert_eq!(unchanged.status, 304, "{}", unchanged.body);
    assert!(unchanged.body.is_empty(), "304 response had a body");
    assert_eq!(unchanged.header("etag"), Some(etag.as_str()));
    let completed = server.request_without_access("GET", "/api/runtime-status", None);
    assert_eq!(completed.status, 200, "{}", completed.body);
    let completed: serde_json::Value = serde_json::from_str(&completed.body).unwrap();
    assert_eq!(completed["trial_available"], true);
    assert!(completed["session"].is_null());

    let credential = serde_json::json!({
        "directive": format!("use token={}", "a".repeat(24))
    });
    let rejected = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives"),
        Some(&credential),
    );
    assert_eq!(rejected.status, 422, "{}", rejected.body);

    let directive_request = serde_json::json!({
        "directive": "Keep the output sorted",
        "permission": "any_file",
        "targets": []
    });
    let proposed = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives"),
        Some(&directive_request),
    );
    assert_eq!(proposed.status, 200, "{}", proposed.body);
    let proposed_json: serde_json::Value = serde_json::from_str(&proposed.body).unwrap();
    assert_eq!(
        proposed_json["scrubbed_directive"],
        "Keep the output sorted"
    );
    let first_hash = proposed_json["directive_hash"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(first_hash.starts_with("sha256:"));
    assert_eq!(proposed_json["proposal_version"], 2);
    assert_eq!(proposed_json["selection_required"], false);
    assert_eq!(proposed_json["permission"], "any_file");
    assert_eq!(proposed_json["targets"], serde_json::json!([]));
    let replacement_request = serde_json::json!({
        "directive": "Keep the output sorted",
        "permission": "only_these_files",
        "targets": ["cli/main.py"]
    });
    let replacement = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives"),
        Some(&replacement_request),
    );
    assert_eq!(replacement.status, 200, "{}", replacement.body);
    let replacement_json: serde_json::Value = serde_json::from_str(&replacement.body).unwrap();
    assert_eq!(replacement_json["permission"], "only_these_files");
    assert_eq!(
        replacement_json["targets"],
        serde_json::json!(["cli/main.py"])
    );
    let directive_hash = replacement_json["directive_hash"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(directive_hash, first_hash);
    let stale_confirmation = serde_json::json!({
        "permission": "any_file",
        "targets": []
    });
    let stale = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives/{first_hash}"),
        Some(&stale_confirmation),
    );
    assert_eq!(stale.status, 412, "{}", stale.body);
    assert_eq!(stale.json()["code"], "trial_confirmation_stale");
    let wrong_hash = format!("sha256:{}", "f".repeat(64));
    let unconfirmed = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives/{wrong_hash}"),
        None,
    );
    assert_eq!(unconfirmed.status, 400, "{}", unconfirmed.body);

    let confirmed_selection = serde_json::json!({
        "permission": "only_these_files",
        "targets": ["cli/main.py"]
    });
    let continued = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives/{directive_hash}"),
        Some(&confirmed_selection),
    );
    assert_eq!(continued.status, 202, "{}", continued.body);
    let continued_json = continued.json();
    let continuation_plan = continued_json["continuation_plan"].as_str().unwrap();
    assert!(
        workspace
            .join("sessions")
            .join(id)
            .join(continuation_plan)
            .is_file()
    );
    assert!(
        !workspace.join(continuation_plan).exists(),
        "continuation plan escaped to execution-root top level"
    );
    let intervention = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives"),
        Some(&directive_request),
    );
    assert_eq!(intervention.status, 409, "{}", intervention.body);
    wait_for_session_gate(&server, id, "gate_3", SESSION_STATE_TIMEOUT);
    let continuation_args = std::fs::read_to_string(
        delegated_events
            .parent()
            .unwrap()
            .join("delegated-args.txt"),
    )
    .unwrap();
    let continuation_args = continuation_args.lines().collect::<Vec<_>>();
    assert!(continuation_args.contains(&"--run-ultra-plan"));
    assert!(continuation_args.windows(2).any(|arguments| {
        arguments[0] == "--cwd" && arguments[1] == session_workspace.to_string_lossy()
    }));
    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);
    let canonical_run = runs_dir(&workspace).join(id);
    let legacy_runs = workspace.join(".anvil/runs");
    std::fs::create_dir_all(&legacy_runs).unwrap();
    std::fs::rename(&canonical_run, legacy_runs.join(id)).unwrap();

    let legacy_detail = server.request("GET", &format!("/api/sessions/{id}"), None);
    assert_eq!(legacy_detail.status, 200, "{}", legacy_detail.body);
    assert!(
        legacy_detail.json()["events_path"]
            .as_str()
            .unwrap()
            .starts_with(".anvil/runs/"),
        "{}",
        legacy_detail.body
    );
    let legacy_events = server.request("GET", &format!("/api/sessions/{id}/events?tail=1"), None);
    assert_eq!(legacy_events.status, 200, "{}", legacy_events.body);
    let legacy_index = server.request("GET", "/api/sessions", None);
    assert_eq!(legacy_index.status, 200, "{}", legacy_index.body);
    assert!(
        legacy_index.json()["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|session| session["id"] == id),
        "{}",
        legacy_index.body
    );
    server.stop();
}

fn directive_gate3_fixture(
    temp: &tempfile::TempDir,
    continuation_commands: &str,
    environment: &[(&str, &str)],
) -> (Server, String, std::path::PathBuf, std::path::PathBuf) {
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp.path().join("directive-commandagent");
    let stop = r#"{"event":"tui_command_stop","ok":true,"status":"completed","assurance_level":"full","final_acceptance_status":"full_success","effective_profile":"python-cli","profile":"python-cli","completion_contract_path":".commandagent/completion-contract-ultra-plan-run.json","completion_contract_verification_enabled":true,"external_contract_checked":true,"external_contract_ok":true}"#;
    let script = format!(
        r#"#!/bin/sh
if [ "${{1-}}" = "--version" ]; then printf 'commandagent 0.1.0 test\n'; exit 0; fi
mkdir -p .commandagent
printf '%s\n' '{{"required_paths":["README.md"],"verify_commands":["python3 verify_check.py"],"goal":"fixture"}}' > .commandagent/completion-contract-ultra-plan-run.json
printf '%s\n' 'import pathlib, time' 'if pathlib.Path("slow-check").exists(): time.sleep(2)' 'print("ok")' > verify_check.py
printf '%s\n' 'doc' > README.md
case " $* " in
  *" --run-ultra-plan "*)
{continuation_commands}
    ;;
  *)
    printf '%s\n' '{stop}' > "$COMMANDAGENT_EVAL_EVENTS"
    ;;
esac
"#
    );
    exec_fixture::stage(&cli, Some(&script), "755");
    let server = if environment.is_empty() {
        Server::start(&workspace, &cli)
    } else {
        Server::start_with_delegate_env(&workspace, &cli, environment)
    };
    let created = launch_fixture_session(&server);
    let id = created["id"].as_str().unwrap().to_string();
    wait_for_session_gate(&server, &id, "gate_3", SESSION_STATE_TIMEOUT);
    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);
    let execution_workspace = workspace.join("sessions").join(&id);
    (server, id, workspace, execution_workspace)
}

fn tree_contains_text(root: &std::path::Path, needle: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(root) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if tree_contains_text(&path, needle) {
                return true;
            }
        } else if std::fs::read_to_string(&path)
            .ok()
            .is_some_and(|text| text.contains(needle))
        {
            return true;
        }
    }
    false
}

#[cfg(unix)]
#[test]
fn directive_api_validation_selection_old_screen_and_stored_any_file() {
    let temp = tempfile::tempdir().unwrap();
    let (mut server, id, workspace, execution) =
        directive_gate3_fixture(&temp, r#"    printf '%s\n' 'other' > other.txt"#, &[]);
    let events = runs_dir(&workspace).join(&id).join("events.jsonl");
    let run_state = runs_dir(&workspace).join(&id).join("state");
    let before = std::fs::read(&events).unwrap();
    let suggestions = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives"),
        Some(&serde_json::json!({"directive": "update README.md"})),
    );
    assert_eq!(suggestions.status, 200, "{}", suggestions.body);
    let suggestions = suggestions.json();
    assert!(suggestions["directive_hash"].is_null());
    assert_eq!(suggestions["selection_required"], true);
    assert_eq!(
        suggestions["suggested_targets"],
        serde_json::json!(["README.md"])
    );
    assert_eq!(std::fs::read(&events).unwrap(), before);

    let non_hash = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives/not-a-hash"),
        Some(&serde_json::json!({})),
    );
    assert_eq!(non_hash.status, 400, "{}", non_hash.body);
    assert_eq!(non_hash.json()["code"], "trial_request_invalid");

    let any_file = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives"),
        Some(&serde_json::json!({
            "directive": "update README.md",
            "permission": "any_file"
        })),
    );
    assert_eq!(any_file.status, 200, "{}", any_file.body);
    let hash = any_file.json()["directive_hash"]
        .as_str()
        .unwrap()
        .to_string();
    let artifact = run_state
        .join("boundary-directives")
        .join(format!("{}.json", hash.trim_start_matches("sha256:")));
    let stored: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&artifact).unwrap()).unwrap();
    assert_eq!(stored["follow_up_scope"]["permission"], "any_file");
    assert!(stored["follow_up_scope"]["targets"].is_null());

    let second = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives"),
        Some(&serde_json::json!({
            "directive": "update README.md",
            "permission": "only_these_files",
            "targets": ["README.md"]
        })),
    );
    assert_eq!(second.status, 200, "{}", second.body);
    let hash2 = second.json()["directive_hash"]
        .as_str()
        .unwrap()
        .to_string();
    let changed = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives/{hash2}"),
        Some(&serde_json::json!({
            "permission": "any_file",
            "targets": []
        })),
    );
    assert_eq!(changed.status, 422, "{}", changed.body);
    assert_eq!(changed.json()["code"], "trial_directive_selection_changed");

    std::fs::create_dir_all(execution.join("folder")).unwrap();
    for (permission, targets, expected) in [
        ("only_these_files", serde_json::json!(["folder"]), 422),
        (
            "only_these_files",
            serde_json::json!([".commandagent/secret.txt"]),
            422,
        ),
        ("only_these_files", serde_json::json!(["new-doc.md"]), 200),
    ] {
        let response = server.request(
            "POST",
            &format!("/api/sessions/{id}/directives"),
            Some(&serde_json::json!({
                "directive": "update the docs",
                "permission": permission,
                "targets": targets
            })),
        );
        assert_eq!(response.status, expected, "{}", response.body);
        if expected == 422 {
            assert_eq!(response.json()["code"], "trial_directive_selection_invalid");
        }
    }

    let old_artifact_value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&artifact).unwrap()).unwrap();
    let mut old_artifact = old_artifact_value
        .as_object()
        .expect("directive artifact object")
        .clone();
    old_artifact.remove("proposal_version");
    old_artifact.remove("follow_up_scope");
    let old_artifact = serde_json::Value::Object(old_artifact);
    let mut old_bytes = serde_json::to_vec_pretty(&old_artifact).unwrap();
    old_bytes.push(b'\n');
    let old_hash = format!("sha256:{:x}", Sha256::digest(&old_bytes));
    let old_path = run_state
        .join("boundary-directives")
        .join(format!("{}.json", old_hash.trim_start_matches("sha256:")));
    std::fs::write(&old_path, &old_bytes).unwrap();
    for body in [None, Some(serde_json::json!({}))] {
        let previous = server.request(
            "POST",
            &format!("/api/sessions/{id}/directives/{old_hash}"),
            body.as_ref(),
        );
        assert_eq!(previous.status, 422, "{}", previous.body);
        assert_eq!(
            previous.json()["code"],
            "trial_directive_proposal_version_unsupported"
        );
    }
    server.stop();
}

#[cfg(unix)]
#[test]
fn directive_api_secret_target_is_refused_in_proposal_and_confirmation_without_records() {
    let secret = "configured-target-secret-1234567890";
    let temp = tempfile::tempdir().unwrap();
    let (mut server, id, workspace, _) = directive_gate3_fixture(
        &temp,
        r#"    printf '%s\n' 'other' > other.txt"#,
        &[("OPENAI_API_KEY", secret)],
    );
    let secret_target = format!("notes-{secret}.md");
    let proposal = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives"),
        Some(&serde_json::json!({
            "directive": "update the notes",
            "permission": "only_these_files",
            "targets": [secret_target.clone()]
        })),
    );
    assert_eq!(proposal.status, 422, "{}", proposal.body);
    assert_eq!(proposal.json()["code"], "trial_directive_selection_invalid");
    assert!(!proposal.body.contains(secret));

    let bound = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives"),
        Some(&serde_json::json!({
            "directive": "update README.md",
            "permission": "any_file"
        })),
    );
    assert_eq!(bound.status, 200, "{}", bound.body);
    let hash = bound.json()["directive_hash"].as_str().unwrap().to_string();
    let confirmation = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives/{hash}"),
        Some(&serde_json::json!({
            "permission": "only_these_files",
            "targets": [secret_target]
        })),
    );
    assert_eq!(confirmation.status, 422, "{}", confirmation.body);
    assert_eq!(
        confirmation.json()["code"],
        "trial_directive_selection_invalid"
    );
    assert!(!confirmation.body.contains(secret));
    assert!(!tree_contains_text(&workspace, secret));
    server.stop();
}

#[cfg(unix)]
#[test]
fn check_again_api_failure_success_lock_release_and_verdict_record() {
    let temp = tempfile::tempdir().unwrap();
    let stop = r#"{"event":"tui_command_stop","ok":true,"status":"completed","assurance_level":"full","final_acceptance_status":"full_success","effective_profile":"python-cli","profile":"python-cli"}"#;
    let continuation = format!(
        r#"    printf '%s\n' 'other' > other.txt
    printf '%s\n' '{stop}' >> "$COMMANDAGENT_EVAL_EVENTS""#
    );
    let (mut server, id, workspace, execution) = directive_gate3_fixture(&temp, &continuation, &[]);
    let proposed = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives"),
        Some(&serde_json::json!({
            "directive": "update README.md",
            "permission": "only_these_files",
            "targets": ["README.md"]
        })),
    );
    assert_eq!(proposed.status, 200, "{}", proposed.body);
    let hash = proposed.json()["directive_hash"]
        .as_str()
        .unwrap()
        .to_string();
    let confirmed = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives/{hash}"),
        Some(&serde_json::json!({
            "permission": "only_these_files",
            "targets": ["README.md"]
        })),
    );
    assert_eq!(confirmed.status, 202, "{}", confirmed.body);
    wait_for_session_gate(&server, &id, "gate_4", SESSION_STATE_TIMEOUT);
    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);

    let failed = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives/check-again"),
        Some(&serde_json::json!({})),
    );
    assert_eq!(failed.status, 200, "{}", failed.body);
    assert_eq!(failed.json()["state"], "failed");
    let lease = server.request("GET", "/api/trial-workspace", None);
    assert_eq!(lease.json()["status"], "idle");

    std::fs::remove_file(execution.join("other.txt")).unwrap();
    let unchanged = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives/check-again"),
        Some(&serde_json::json!({})),
    );
    assert_eq!(unchanged.status, 200, "{}", unchanged.body);
    assert_eq!(unchanged.json()["state"], "failed", "{}", unchanged.body);
    let lease = server.request("GET", "/api/trial-workspace", None);
    assert_eq!(lease.json()["status"], "idle");

    std::fs::write(execution.join("README.md"), "updated\n").unwrap();
    let passed = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives/check-again"),
        Some(&serde_json::json!({})),
    );
    assert_eq!(passed.status, 200, "{}", passed.body);
    assert_eq!(passed.json()["state"], "passed", "{}", passed.body);
    let events =
        std::fs::read_to_string(runs_dir(&workspace).join(&id).join("events.jsonl")).unwrap();
    assert!(events.contains("\"event\":\"follow_up_host_verdict\""));
    assert!(events.contains("\"verdict\":\"passed\""));
    let lease = server.request("GET", "/api/trial-workspace", None);
    assert_eq!(lease.json()["status"], "idle");
    server.stop();

    let slow = tempfile::tempdir().unwrap();
    let slow_continuation = format!(
        r#"    sleep 1
    printf '%s\n' 'other' > other.txt
    printf '%s\n' '{stop}' >> "$COMMANDAGENT_EVAL_EVENTS""#
    );
    let (mut slow_server, slow_id, _, slow_execution) =
        directive_gate3_fixture(&slow, &slow_continuation, &[]);
    let proposed = slow_server.request(
        "POST",
        &format!("/api/sessions/{slow_id}/directives"),
        Some(&serde_json::json!({
            "directive": "update README.md",
            "permission": "only_these_files",
            "targets": ["README.md"]
        })),
    );
    assert_eq!(proposed.status, 200, "{}", proposed.body);
    let hash = proposed.json()["directive_hash"]
        .as_str()
        .unwrap()
        .to_string();
    let confirmed = slow_server.request(
        "POST",
        &format!("/api/sessions/{slow_id}/directives/{hash}"),
        Some(&serde_json::json!({
            "permission": "only_these_files",
            "targets": ["README.md"]
        })),
    );
    assert_eq!(confirmed.status, 202, "{}", confirmed.body);
    let conflict = slow_server.request(
        "POST",
        &format!("/api/sessions/{slow_id}/directives/check-again"),
        Some(&serde_json::json!({})),
    );
    assert_eq!(conflict.status, 409, "{}", conflict.body);
    wait_for_session_gate(&slow_server, &slow_id, "gate_4", SESSION_STATE_TIMEOUT);
    wait_for_idle_lease(&slow_server, gui_wait::IDLE_LEASE_TIMEOUT);
    std::fs::write(slow_execution.join("slow-check"), "slow").unwrap();
    let slow_server_ref = &slow_server;
    let first = std::thread::scope(|scope| {
        let handle = scope.spawn(|| {
            slow_server_ref.request(
                "POST",
                &format!("/api/sessions/{slow_id}/directives/check-again"),
                Some(&serde_json::json!({})),
            )
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let lease = slow_server.request("GET", "/api/trial-workspace", None);
            if lease.json()["status"] == "running" {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "check-again never took the workspace lock: {}",
                lease.body
            );
            std::thread::sleep(Duration::from_millis(25));
        }
        let second = slow_server.request(
            "POST",
            &format!("/api/sessions/{slow_id}/directives/check-again"),
            Some(&serde_json::json!({})),
        );
        assert_eq!(second.status, 409, "{}", second.body);
        handle.join().unwrap()
    });
    assert_eq!(first.status, 200, "{}", first.body);
    assert_eq!(first.json()["state"], "failed");
    let lease = slow_server.request("GET", "/api/trial-workspace", None);
    assert_eq!(lease.json()["status"], "idle");
    slow_server.stop();
}

#[cfg(unix)]
#[test]
fn gate_four_directive_request_and_response_bytes_stay_legacy() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp.path().join("gate-four-commandagent");
    let script = r#"#!/bin/sh
if [ "${1-}" = "--version" ]; then printf 'commandagent 0.1.0 test\n'; exit 0; fi
mkdir -p .commandagent/plans
printf '%s\n' 'goal: "recover"' 'profile: "python-cli"' 'style: "recovery"' 'intent: "create"' 'phases:' '  - id: "repair"' '    prompt: "repair"' '  - id: "verify"' '    prompt: "verify"' > .commandagent/plans/recovery.yaml
printf '%s\n' '{"event":"tui_command_stop","ok":false,"status":"failed","assurance_level":"none","effective_profile":"python-cli","profile":"python-cli","stop_reason":"failed","recovery_ultra_plan_path":".commandagent/plans/recovery.yaml"}' > "$COMMANDAGENT_EVAL_EVENTS"
"#;
    exec_fixture::stage(&cli, Some(script), "755");
    let mut server = Server::start(&workspace, &cli);
    let created = launch_fixture_session(&server);
    let id = created["id"].as_str().unwrap().to_string();
    wait_for_session_gate(&server, &id, "gate_4", SESSION_STATE_TIMEOUT);
    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);
    let proposal = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives"),
        Some(&serde_json::json!({"directive": "repair README"})),
    );
    assert_eq!(proposal.status, 200, "{}", proposal.body);
    let proposal_json = proposal.json();
    let mut proposal_keys = proposal_json
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    proposal_keys.sort();
    assert_eq!(
        proposal_keys,
        vec![
            "confirmation_required",
            "directive_hash",
            "directive_round",
            "issued_gate",
            "scrubbed_directive",
        ]
    );
    assert_eq!(proposal_json["issued_gate"], "gate_4");
    assert_eq!(proposal_json["confirmation_required"], true);
    assert_eq!(proposal_json["scrubbed_directive"], "repair README");
    let hash = proposal_json["directive_hash"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        proposal.body.replace(&hash, "<directive_hash>"),
        r#"{"directive_hash":"<directive_hash>","directive_round":1,"issued_gate":"gate_4","scrubbed_directive":"repair README","confirmation_required":true}"#
    );
    let artifact = runs_dir(&workspace)
        .join(&id)
        .join("state/boundary-directives")
        .join(format!("{}.json", hash.trim_start_matches("sha256:")));
    let stored: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&artifact).unwrap()).unwrap();
    let mut stored_keys = stored
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    stored_keys.sort();
    assert_eq!(
        stored_keys,
        vec![
            "epoch",
            "issued_gate",
            "raw",
            "round",
            "schema_version",
            "target_run_id",
        ]
    );
    assert_eq!(stored["issued_gate"], "gate_4");
    let confirmed = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives/{hash}"),
        Some(&serde_json::json!({})),
    );
    assert_eq!(confirmed.status, 202, "{}", confirmed.body);
    let confirmed_json = confirmed.json();
    let mut confirmed_keys = confirmed_json
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    confirmed_keys.sort();
    assert_eq!(
        confirmed_keys,
        vec![
            "continuation_plan",
            "directive_hash",
            "directive_round",
            "process_generation",
            "status",
            "target_run_id",
        ]
    );
    let mut confirmed_normalized = confirmed.body.clone();
    for (value, placeholder) in [
        (hash.as_str(), "<directive_hash>"),
        (
            confirmed_json["target_run_id"].as_str().unwrap(),
            "<target_run_id>",
        ),
        (
            confirmed_json["continuation_plan"].as_str().unwrap(),
            "<continuation_plan>",
        ),
        (
            confirmed_json["process_generation"].as_str().unwrap(),
            "<process_generation>",
        ),
    ] {
        confirmed_normalized = confirmed_normalized.replace(value, placeholder);
    }
    assert_eq!(
        confirmed_normalized,
        r#"{"directive_hash":"<directive_hash>","directive_round":1,"target_run_id":"<target_run_id>","continuation_plan":"<continuation_plan>","process_generation":"<process_generation>","status":"starting"}"#
    );
    server.stop();
}

#[cfg(unix)]
#[test]
fn check_again_without_end_record_keeps_recovery_required_and_blocks_next_requests() {
    for continuation in ["    :\n    exit 0", "    exit 1"] {
        let temp = tempfile::tempdir().unwrap();
        let (mut server, id, _, _) = directive_gate3_fixture(&temp, continuation, &[]);
        let proposed = server.request(
            "POST",
            &format!("/api/sessions/{id}/directives"),
            Some(&serde_json::json!({
                "directive": "update README.md",
                "permission": "any_file"
            })),
        );
        assert_eq!(proposed.status, 200, "{}", proposed.body);
        let hash = proposed.json()["directive_hash"]
            .as_str()
            .unwrap()
            .to_string();
        let confirmed = server.request(
            "POST",
            &format!("/api/sessions/{id}/directives/{hash}"),
            Some(&serde_json::json!({
                "permission": "any_file",
                "targets": []
            })),
        );
        assert_eq!(confirmed.status, 202, "{}", confirmed.body);
        wait_for_recovery_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);
        let lease = server.request("GET", "/api/trial-workspace", None);
        assert_eq!(
            lease.json(),
            serde_json::json!({
                "status": "recovery_required",
                "session_id": id,
            }),
            "{}",
            lease.body
        );
        let failed = server.request(
            "POST",
            &format!("/api/sessions/{id}/directives/check-again"),
            Some(&serde_json::json!({})),
        );
        assert_eq!(failed.status, 409, "{}", failed.body);
        assert_eq!(
            failed.json()["code"],
            "trial_workspace_recovery_required",
            "{}",
            failed.body
        );
        let next = server.request(
            "POST",
            &format!("/api/sessions/{id}/directives"),
            Some(&serde_json::json!({
                "directive": "next request",
                "permission": "any_file"
            })),
        );
        assert_eq!(next.status, 200, "{}", next.body);
        let next_hash = next.json()["directive_hash"].as_str().unwrap().to_string();
        let next_confirmed = server.request(
            "POST",
            &format!("/api/sessions/{id}/directives/{next_hash}"),
            Some(&serde_json::json!({
                "permission": "any_file",
                "targets": []
            })),
        );
        assert_eq!(next_confirmed.status, 409, "{}", next_confirmed.body);
        assert_eq!(
            next_confirmed.json()["code"],
            "trial_workspace_recovery_required",
            "{}",
            next_confirmed.body
        );
        server.stop();
    }
}

#[cfg(unix)]
#[test]
fn follow_up_without_end_record_and_live_grandchild_keeps_recovery_required() {
    for (case, code) in [
        ("same_group", "import time; time.sleep(30)"),
        ("setsid", "import os,time; os.setsid(); time.sleep(30)"),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let marker = format!(
            "grandchild-marker-{}-{case}",
            temp.path().file_name().unwrap().to_string_lossy()
        );
        let launch = format!(
            "    python3 -c '{code}; pass # {marker}' &\n    echo $! > grandchild.pid\n    exit 1"
        );
        let (mut server, id, _, execution) = directive_gate3_fixture(&temp, &launch, &[]);
        let proposed = server.request(
            "POST",
            &format!("/api/sessions/{id}/directives"),
            Some(&serde_json::json!({
                "directive": "update README.md",
                "permission": "any_file"
            })),
        );
        assert_eq!(proposed.status, 200, "{}", proposed.body);
        let hash = proposed.json()["directive_hash"]
            .as_str()
            .unwrap()
            .to_string();
        let confirmed = server.request(
            "POST",
            &format!("/api/sessions/{id}/directives/{hash}"),
            Some(&serde_json::json!({
                "permission": "any_file",
                "targets": []
            })),
        );
        assert_eq!(confirmed.status, 202, "{}", confirmed.body);
        wait_for_recovery_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);
        let lease = server.request("GET", "/api/trial-workspace", None);
        assert_eq!(
            lease.json(),
            serde_json::json!({
                "status": "recovery_required",
                "session_id": id,
            }),
            "{}",
            lease.body
        );
        let checked = server.request(
            "POST",
            &format!("/api/sessions/{id}/directives/check-again"),
            Some(&serde_json::json!({})),
        );
        assert_eq!(checked.status, 409, "{}", checked.body);
        assert_eq!(
            checked.json()["code"],
            "trial_workspace_recovery_required",
            "{}",
            checked.body
        );
        let next = server.request(
            "POST",
            &format!("/api/sessions/{id}/directives"),
            Some(&serde_json::json!({
                "directive": "next request",
                "permission": "any_file"
            })),
        );
        assert_eq!(next.status, 200, "{}", next.body);
        let next_hash = next.json()["directive_hash"].as_str().unwrap().to_string();
        let next_confirmed = server.request(
            "POST",
            &format!("/api/sessions/{id}/directives/{next_hash}"),
            Some(&serde_json::json!({
                "permission": "any_file",
                "targets": []
            })),
        );
        assert_eq!(next_confirmed.status, 409, "{}", next_confirmed.body);
        assert_eq!(
            next_confirmed.json()["code"],
            "trial_workspace_recovery_required",
            "{}",
            next_confirmed.body
        );
        kill_recorded_grandchild(&execution.join("grandchild.pid"), &marker);
        server.stop();
    }
}

#[cfg(unix)]
#[test]
fn follow_up_profile_mismatch_detail_shows_failure_and_allows_check_again_and_next_request() {
    let temp = tempfile::tempdir().unwrap();
    let stop = r#"{"event":"tui_command_stop","ok":true,"status":"completed","assurance_level":"full","final_acceptance_status":"full_success","effective_profile":"data","profile":"data"}"#;
    let continuation = format!(
        r#"    printf '%s\n' 'other' > other.txt
    printf '%s\n' '{stop}' >> "$COMMANDAGENT_EVAL_EVENTS""#
    );
    let (mut server, id, _, execution) = directive_gate3_fixture(&temp, &continuation, &[]);
    let proposed = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives"),
        Some(&serde_json::json!({
            "directive": "update README.md",
            "permission": "only_these_files",
            "targets": ["README.md"]
        })),
    );
    assert_eq!(proposed.status, 200, "{}", proposed.body);
    let hash = proposed.json()["directive_hash"]
        .as_str()
        .unwrap()
        .to_string();
    let confirmed = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives/{hash}"),
        Some(&serde_json::json!({
            "permission": "only_these_files",
            "targets": ["README.md"]
        })),
    );
    assert_eq!(confirmed.status, 202, "{}", confirmed.body);
    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);
    let detail = server.request("GET", &format!("/api/sessions/{id}"), None);
    assert_eq!(detail.status, 200, "{}", detail.body);
    let detail_json = detail.json();
    assert!(
        detail_json["gate"] == "gate_4" || detail_json["gate"] == "failure",
        "{}",
        detail.body
    );
    assert!(detail.body.contains("failed"), "{}", detail.body);
    let checked = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives/check-again"),
        Some(&serde_json::json!({})),
    );
    assert_eq!(checked.status, 200, "{}", checked.body);
    assert_eq!(checked.json()["state"], "failed");
    std::fs::remove_file(execution.join("other.txt")).unwrap();
    let next = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives"),
        Some(&serde_json::json!({
            "directive": "next request",
            "permission": "any_file"
        })),
    );
    assert_eq!(next.status, 200, "{}", next.body);
    let next_hash = next.json()["directive_hash"].as_str().unwrap().to_string();
    let next_confirmed = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives/{next_hash}"),
        Some(&serde_json::json!({
            "permission": "any_file",
            "targets": []
        })),
    );
    assert_eq!(next_confirmed.status, 202, "{}", next_confirmed.body);
    server.stop();
}

#[cfg(unix)]
#[test]
fn directive_confirmation_failure_after_lock_releases_it_for_retry() {
    let temp = tempfile::tempdir().unwrap();
    let stop = r#"{"event":"tui_command_stop","ok":true,"status":"completed","assurance_level":"full","final_acceptance_status":"full_success","effective_profile":"python-cli","profile":"python-cli"}"#;
    let continuation = format!(
        r#"    printf '%s\n' 'other' > other.txt
    printf '%s\n' '{stop}' >> "$COMMANDAGENT_EVAL_EVENTS""#
    );
    let (mut server, id, workspace, _) = directive_gate3_fixture(&temp, &continuation, &[]);
    let first = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives"),
        Some(&serde_json::json!({
            "directive": "update README.md",
            "permission": "only_these_files",
            "targets": ["README.md"]
        })),
    );
    assert_eq!(first.status, 200, "{}", first.body);
    let first_hash = first.json()["directive_hash"].as_str().unwrap().to_string();
    let first_confirmed = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives/{first_hash}"),
        Some(&serde_json::json!({
            "permission": "only_these_files",
            "targets": ["README.md"]
        })),
    );
    assert_eq!(first_confirmed.status, 202, "{}", first_confirmed.body);
    wait_for_session_gate(&server, &id, "gate_4", SESSION_STATE_TIMEOUT);
    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);
    let second = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives"),
        Some(&serde_json::json!({
            "directive": "second request",
            "permission": "only_these_files",
            "targets": ["README.md"]
        })),
    );
    assert_eq!(second.status, 200, "{}", second.body);
    let second_hash = second.json()["directive_hash"]
        .as_str()
        .unwrap()
        .to_string();
    let metadata = runs_dir(&workspace)
        .join(&id)
        .join("state")
        .join("boundary-directive-runs")
        .join(format!("{}.json", first_hash.trim_start_matches("sha256:")));
    let metadata_bytes = std::fs::read(&metadata).unwrap();
    std::fs::remove_file(&metadata).unwrap();
    let failed = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives/{second_hash}"),
        Some(&serde_json::json!({
            "permission": "only_these_files",
            "targets": ["README.md"]
        })),
    );
    assert_eq!(failed.status, 400, "{}", failed.body);
    let lease = server.request("GET", "/api/trial-workspace", None);
    assert_eq!(lease.json()["status"], "idle", "{}", lease.body);
    std::fs::write(&metadata, metadata_bytes).unwrap();
    let retried = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives/{second_hash}"),
        Some(&serde_json::json!({
            "permission": "only_these_files",
            "targets": ["README.md"]
        })),
    );
    assert_eq!(retried.status, 202, "{}", retried.body);
    server.stop();
}

#[cfg(unix)]
#[test]
fn directive_confirmation_start_failure_releases_lock_for_next_request() {
    let temp = tempfile::tempdir().unwrap();
    let (mut server, id, _, _) = directive_gate3_fixture(&temp, "    :", &[]);
    let first = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives"),
        Some(&serde_json::json!({
            "directive": "update README.md",
            "permission": "only_these_files",
            "targets": ["README.md"]
        })),
    );
    assert_eq!(first.status, 200, "{}", first.body);
    let first_hash = first.json()["directive_hash"].as_str().unwrap().to_string();
    let cli = temp.path().join("directive-commandagent");
    let backup = temp.path().join("directive-commandagent.bak");
    std::fs::rename(&cli, &backup).unwrap();
    let failed = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives/{first_hash}"),
        Some(&serde_json::json!({
            "permission": "only_these_files",
            "targets": ["README.md"]
        })),
    );
    assert_eq!(failed.status, 500, "{}", failed.body);
    let lease = server.request("GET", "/api/trial-workspace", None);
    assert_eq!(lease.json()["status"], "idle", "{}", lease.body);
    std::fs::rename(&backup, &cli).unwrap();
    let next = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives"),
        Some(&serde_json::json!({
            "directive": "next request",
            "permission": "only_these_files",
            "targets": ["README.md"]
        })),
    );
    assert_eq!(next.status, 200, "{}", next.body);
    let next_hash = next.json()["directive_hash"].as_str().unwrap().to_string();
    let next_confirmed = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives/{next_hash}"),
        Some(&serde_json::json!({
            "permission": "only_these_files",
            "targets": ["README.md"]
        })),
    );
    assert_eq!(next_confirmed.status, 202, "{}", next_confirmed.body);
    server.stop();
}

#[cfg(unix)]
#[test]
fn selected_working_directory_is_hash_bound_persisted_and_reused_after_restart() {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let selected = workspace.join("projects/alpha");
    let alternate = workspace.join("projects/beta");
    std::fs::create_dir_all(&selected).unwrap();
    std::fs::create_dir_all(&alternate).unwrap();
    std::fs::write(selected.join("existing.txt"), "preserve me\n").unwrap();
    let cli = temp.path().join("selected-workspace-commandagent");
    let fixture = include_str!("fixtures/gui_cli_events.jsonl");
    let script = format!(
        r#"#!/bin/sh
pwd -P > "${{COMMANDAGENT_EVAL_EVENTS%/*}}/delegated-cwd.txt"
printf '%s\n' "$@" > "${{COMMANDAGENT_EVAL_EVENTS%/*}}/delegated-args.txt"
case " $* " in
  *" --run-ultra-plan "*) printf '%s' '{}' >> "$COMMANDAGENT_EVAL_EVENTS" ;;
  *) printf '%s' '{}' > "$COMMANDAGENT_EVAL_EVENTS" ;;
esac
"#,
        fixture.replace('\'', "'\\''"),
        fixture.replace('\'', "'\\''"),
    );
    exec_fixture::stage(&cli, Some(&script), "755");
    let mut server = Server::start(&workspace, &cli);

    let mut selected_spec = session_spec();
    selected_spec["working_directory"] = serde_json::json!("projects/alpha");
    let proposal = server.request("POST", "/api/session-proposals", Some(&selected_spec));
    assert_eq!(proposal.status, 200, "{}", proposal.body);
    let proposal = proposal.json();
    assert_eq!(
        proposal["identity"]["workspace"],
        "<execution-root>/projects/alpha"
    );
    assert!(
        proposal["card_markdown"]
            .as_str()
            .unwrap()
            .contains("<execution-root>/projects/alpha")
    );

    let mut alternate_spec = selected_spec.clone();
    alternate_spec["working_directory"] = serde_json::json!("projects/beta");
    let alternate_proposal =
        server.request("POST", "/api/session-proposals", Some(&alternate_spec));
    assert_eq!(
        alternate_proposal.status, 200,
        "{}",
        alternate_proposal.body
    );
    assert_ne!(
        alternate_proposal.json()["card_hash"],
        proposal["card_hash"]
    );
    alternate_spec["confirmation_hash"] = proposal["card_hash"].clone();
    let stale = server.request("POST", "/api/sessions", Some(&alternate_spec));
    assert_eq!(stale.status, 412, "{}", stale.body);

    for invalid in [
        serde_json::json!(selected.to_string_lossy()),
        serde_json::json!("../outside"),
        serde_json::json!("projects/../alpha"),
        serde_json::json!("sessions/legacy"),
        serde_json::json!(".commandagent/runs"),
        serde_json::json!("projects/missing"),
    ] {
        let mut invalid_spec = session_spec();
        invalid_spec["working_directory"] = invalid;
        let rejected = server.request("POST", "/api/session-proposals", Some(&invalid_spec));
        assert_eq!(rejected.status, 422, "{}", rejected.body);
        assert!(
            !rejected.body.contains(workspace.to_string_lossy().as_ref()),
            "{}",
            rejected.body
        );
    }
    let symlink_target = workspace.join("projects/symlink-target");
    std::fs::create_dir(&symlink_target).unwrap();
    symlink(&symlink_target, workspace.join("projects/symlink-alias")).unwrap();
    let mut symlink_spec = session_spec();
    symlink_spec["working_directory"] = serde_json::json!("projects/symlink-alias");
    let rejected = server.request("POST", "/api/session-proposals", Some(&symlink_spec));
    assert_eq!(rejected.status, 422, "{}", rejected.body);

    let mut confirmed = selected_spec;
    confirmed["confirmation_hash"] = proposal["card_hash"].clone();
    let created = server.request("POST", "/api/sessions", Some(&confirmed));
    assert_eq!(created.status, 202, "{}", created.body);
    let id = created.json()["id"].as_str().unwrap().to_string();
    let run_root = runs_dir(&workspace).join(&id);
    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);
    let canonical_selected = selected.canonicalize().unwrap();
    assert_eq!(
        std::fs::read_to_string(run_root.join("delegated-cwd.txt"))
            .unwrap()
            .trim(),
        canonical_selected.to_string_lossy()
    );
    let args = std::fs::read_to_string(run_root.join("delegated-args.txt")).unwrap();
    let args = args.lines().collect::<Vec<_>>();
    assert!(
        args.windows(2)
            .any(|pair| { pair[0] == "--cwd" && pair[1] == canonical_selected.to_string_lossy() })
    );
    assert_eq!(
        std::fs::read_to_string(selected.join("existing.txt")).unwrap(),
        "preserve me\n"
    );
    assert!(!workspace.join("sessions").join(&id).exists());
    assert!(run_root.join("state/gui-working-directory.json").is_file());

    server.stop();
    let mut restarted = Server::start(&workspace, &cli);
    let status = restarted.request("GET", &format!("/api/sessions/{id}"), None);
    assert_eq!(status.status, 200, "{}", status.body);
    assert_eq!(
        status.json()["identity"]["workspace"],
        "<execution-root>/projects/alpha"
    );
    let paths = restarted.request("GET", &format!("/api/sessions/{id}/paths"), None);
    assert_eq!(paths.status, 200, "{}", paths.body);
    assert_eq!(
        paths.json()["working_directory"]["path"],
        canonical_selected.to_string_lossy().as_ref()
    );

    let directive = serde_json::json!({
        "directive": "Keep using the selected directory",
        "permission": "any_file",
        "targets": []
    });
    let proposed = restarted.request(
        "POST",
        &format!("/api/sessions/{id}/directives"),
        Some(&directive),
    );
    assert_eq!(proposed.status, 200, "{}", proposed.body);
    let hash = proposed.json()["directive_hash"]
        .as_str()
        .unwrap()
        .to_string();
    let continued = restarted.request(
        "POST",
        &format!("/api/sessions/{id}/directives/{hash}"),
        Some(&serde_json::json!({ "permission": "any_file", "targets": [] })),
    );
    assert_eq!(continued.status, 202, "{}", continued.body);
    wait_for_idle_lease(&restarted, gui_wait::IDLE_LEASE_TIMEOUT);
    assert_eq!(
        std::fs::read_to_string(run_root.join("delegated-cwd.txt"))
            .unwrap()
            .trim(),
        canonical_selected.to_string_lossy()
    );

    let displaced = workspace.join("projects/alpha-displaced");
    std::fs::rename(&selected, &displaced).unwrap();
    std::fs::create_dir_all(&selected).unwrap();
    let replaced = restarted.request("GET", &format!("/api/sessions/{id}/paths"), None);
    assert_eq!(replaced.status, 404, "{}", replaced.body);
    restarted.stop();
}

#[cfg(unix)]
#[test]
fn selected_working_directory_survives_spawn_rollback() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let selected = workspace.join("existing-project");
    std::fs::create_dir_all(&selected).unwrap();
    std::fs::write(selected.join("keep.txt"), "keep\n").unwrap();
    let cli = temp.path().join("removed-before-spawn-commandagent");
    exec_fixture::stage(
        &cli,
        Some("#!/bin/sh\nprintf 'commandagent test\\n'\n"),
        "755",
    );
    let mut server = Server::start(&workspace, &cli);
    let mut spec = session_spec();
    spec["working_directory"] = serde_json::json!("existing-project");
    let proposal = server.request("POST", "/api/session-proposals", Some(&spec));
    assert_eq!(proposal.status, 200, "{}", proposal.body);
    spec["confirmation_hash"] = proposal.json()["card_hash"].clone();
    std::fs::remove_file(&cli).unwrap();
    let failed = server.request("POST", "/api/sessions", Some(&spec));
    assert_eq!(failed.status, 500, "{}", failed.body);
    assert_eq!(
        std::fs::read_to_string(selected.join("keep.txt")).unwrap(),
        "keep\n"
    );
    assert!(selected.is_dir());
    server.stop();
}

#[cfg(unix)]
#[test]
fn typed_trial_intents_are_validated_frozen_and_delegated() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp.path().join("intent-commandagent");
    exec_fixture::stage(
        &cli,
        Some(
            "#!/bin/sh\nargs_path=\"${COMMANDAGENT_EVAL_EVENTS%/*}/delegated-args.txt\"\n: > \"$args_path\"\nsleep 0.1\nprintf '%s\\n' \"$@\" > \"$args_path\"\nprofile=unknown\nprevious=\nfor argument in \"$@\"; do\n  if [ \"$previous\" = \"--profile\" ]; then profile=$argument; fi\n  previous=$argument\ndone\nprintf '{\"event\":\"tui_command_stop\",\"ok\":true,\"status\":\"completed\",\"effective_profile\":\"%s\",\"assurance_level\":\"full\"}\\n' \"$profile\" > \"$COMMANDAGENT_EVAL_EVENTS\"\n",
        ),
        "755",
    );
    let mut server = Server::start(&workspace, &cli);

    let automatic = session_spec();
    let automatic_proposal = server.request("POST", "/api/session-proposals", Some(&automatic));
    assert_eq!(
        automatic_proposal.status, 200,
        "{}",
        automatic_proposal.body
    );
    assert_eq!(automatic_proposal.json()["identity"]["intent"], "create");
    let mut explicit_null = automatic;
    explicit_null["intent"] = serde_json::Value::Null;
    let explicit_null_proposal =
        server.request("POST", "/api/session-proposals", Some(&explicit_null));
    assert_eq!(
        explicit_null_proposal.status, 200,
        "{}",
        explicit_null_proposal.body
    );
    assert_eq!(explicit_null_proposal.body, automatic_proposal.body);

    for (intent, profile, goal) in [
        (
            "create",
            "python-cli",
            "Fix wording while creating a CLI --pattern filter command",
        ),
        (
            "fix",
            "nextjs",
            "Create a fix for the Next.js compile error",
        ),
        (
            "investigate",
            "data",
            "Fix and investigate the data pipe failure",
        ),
    ] {
        let mut spec = session_spec();
        spec["goal"] = serde_json::json!(goal);
        spec["profile"] = serde_json::json!(profile);
        spec["intent"] = serde_json::json!(intent);
        let proposal = server.request("POST", "/api/session-proposals", Some(&spec));
        assert_eq!(proposal.status, 200, "{}: {}", intent, proposal.body);
        let proposal = proposal.json();
        assert_eq!(proposal["identity"]["intent"], intent);
        assert!(
            proposal["identity"]["route_bases"]
                .as_array()
                .unwrap()
                .iter()
                .all(|basis| !basis.as_str().unwrap().starts_with("request.intent.")),
            "{}",
            proposal["identity"]["route_bases"]
        );

        let mut confirmed = spec;
        confirmed["confirmation_hash"] = proposal["card_hash"].clone();
        let created = server.request("POST", "/api/sessions", Some(&confirmed));
        assert_eq!(created.status, 202, "{}: {}", intent, created.body);
        let id = created.json()["id"].as_str().unwrap().to_string();
        let args_path = runs_dir(&workspace).join(&id).join("delegated-args.txt");
        let status = server.request("GET", &format!("/api/sessions/{id}"), None);
        assert_eq!(status.status, 200, "{}", status.body);
        assert_eq!(status.json()["identity"]["intent"], intent);

        wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);

        assert!(
            args_path.is_file(),
            "{intent} delegate completed without recording arguments"
        );
        let delegated_args = std::fs::read_to_string(&args_path).unwrap();
        let delegated_args = delegated_args.lines().collect::<Vec<_>>();
        for expected in [
            ["--intent", intent],
            ["--provider", "ollama"],
            ["--model", "fixture-executor"],
            ["--planner-provider", "ollama"],
            ["--planner-model", "fixture-planner"],
        ] {
            assert!(
                delegated_args
                    .windows(2)
                    .any(|arguments| arguments == expected),
                "missing {expected:?} in {delegated_args:?}"
            );
        }
    }

    for endpoint in ["/api/session-proposals", "/api/sessions"] {
        for invalid in [serde_json::json!("unknown"), serde_json::json!(7)] {
            let mut spec = session_spec();
            spec["intent"] = invalid;
            if endpoint == "/api/sessions" {
                spec["confirmation_hash"] = serde_json::json!(format!("sha256:{}", "0".repeat(64)));
            }
            let rejected = server.request("POST", endpoint, Some(&spec));
            assert!(
                matches!(rejected.status, 400 | 422),
                "{endpoint}: {}",
                rejected.body
            );
        }
    }
    server.stop();
}

#[cfg(unix)]
#[test]
fn unclassified_nextjs_create_is_unmeasured_confirmed_and_delegated() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp.path().join("unmeasured-nextjs-commandagent");
    exec_fixture::stage(
        &cli,
        Some(
            "#!/bin/sh\nif [ \"${1-}\" = \"--version\" ]; then printf 'commandagent 0.1.0 test\\n'; exit 0; fi\nprintf '%s\\n' \"$@\" > \"${COMMANDAGENT_EVAL_EVENTS%/*}/delegated-args.txt\"\nsleep 0.1\nprintf '%s\\n' '{\"event\":\"tui_command_stop\",\"ok\":true,\"status\":\"completed\",\"effective_profile\":\"nextjs\",\"assurance_level\":\"full\"}' > \"$COMMANDAGENT_EVAL_EVENTS\"\n",
        ),
        "755",
    );
    let mut server = Server::start(&workspace, &cli);
    let spec = serde_json::json!({
        "goal": "・あなたが考える最高にかっこいいToDoアプリを60302ポートで起動可能なnext.jsアプリとして開発してください。",
        "profile": "nextjs",
        "intent": "create",
        "provider": "ollama",
        "model": "fixture-executor",
        "planner_provider": "ollama",
        "planner_model": "fixture-planner"
    });

    let mut automatic = spec.clone();
    automatic.as_object_mut().unwrap().remove("intent");
    let ambiguous = server.request("POST", "/api/session-proposals", Some(&automatic));
    assert_eq!(ambiguous.status, 422, "{}", ambiguous.body);
    assert_eq!(ambiguous.json()["code"], "trial_intent_ambiguous");
    for candidate in ["nextjs × create × Quiz", "nextjs × fix × compile_error_fix"] {
        assert!(
            ambiguous.json()["error"]
                .as_str()
                .unwrap()
                .contains(candidate),
            "missing {candidate:?}: {}",
            ambiguous.body
        );
    }

    let proposal = server.request("POST", "/api/session-proposals", Some(&spec));
    assert_eq!(proposal.status, 200, "{}", proposal.body);
    let proposal = proposal.json();
    assert_eq!(proposal["identity"]["profile"], "nextjs");
    assert_eq!(proposal["identity"]["intent"], "create");
    assert_eq!(proposal["identity"]["task_family"], "unknown");
    assert_eq!(proposal["identity"]["band_full"], 0);
    assert_eq!(proposal["identity"]["band_denominator"], 0);
    assert_eq!(proposal["identity"]["band_rate"], "未計測");
    assert_eq!(proposal["identity"]["band_arm"], "未計測");
    assert_eq!(proposal["identity"]["band_measurement"], "未計測");
    assert_eq!(proposal["identity"]["band_source"], "未計測");
    assert_eq!(
        proposal["identity"]["contract_checks"],
        serde_json::json!([
            "build",
            "browser_route",
            "interaction_state",
            "T1_testimony"
        ])
    );
    assert!(
        proposal["identity"]["route_bases"]
            .as_array()
            .unwrap()
            .iter()
            .any(|basis| basis == "gui.family.unmeasured=未計測")
    );
    assert_eq!(
        proposal["price"],
        serde_json::json!({
            "duration_n": 0,
            "average_duration_seconds": null,
            "cost_n": 0,
            "average_cost_usd": null,
            "source": "未計測"
        })
    );
    let card = proposal["card_markdown"].as_str().unwrap();
    for expected in [
        "# Gate 1 — 実行前の確認",
        "unknown (unknown)",
        "全必須チェックに合格した実行: 0件中0件 (未計測)",
        "比較対象: 未計測; 未計測 までの証跡",
        "類似実行の平均所要時間: 未計測",
        "証跡の参照先: 未計測",
    ] {
        assert!(card.contains(expected), "missing {expected:?}: {card}");
    }

    let repeated = server.request("POST", "/api/session-proposals", Some(&spec));
    assert_eq!(repeated.status, 200, "{}", repeated.body);
    assert_eq!(repeated.json()["card_hash"], proposal["card_hash"]);

    let mut confirmed = spec.clone();
    confirmed["confirmation_hash"] = proposal["card_hash"].clone();
    let created = server.request("POST", "/api/sessions", Some(&confirmed));
    assert_eq!(created.status, 202, "{}", created.body);
    assert_eq!(created.json()["gate"], "gate_2");
    let id = created.json()["id"].as_str().unwrap().to_string();
    let run_root = runs_dir(&workspace).join(&id);
    gui_wait::wait_for_file_content(
        &gui_wait::SystemClock::new(),
        &run_root.join("delegated-args.txt"),
        "the delegated Next.js create arguments",
        DELEGATED_ARTIFACT_TIMEOUT,
        |args| {
            let args = args.lines().collect::<Vec<_>>();
            args.windows(2).any(|pair| pair == ["--profile", "nextjs"])
                && args.windows(2).any(|pair| pair == ["--intent", "create"])
        },
    );
    let delegated = std::fs::read_to_string(run_root.join("delegated-args.txt")).unwrap();
    let delegated = delegated.lines().collect::<Vec<_>>();
    assert!(
        delegated
            .windows(2)
            .any(|pair| pair == ["--profile", "nextjs"]),
        "{delegated:?}"
    );
    assert!(
        delegated
            .windows(2)
            .any(|pair| pair == ["--intent", "create"]),
        "{delegated:?}"
    );
    let confirmation_root = run_root.join("state/boundary-confirmations");
    let confirmation_path = std::fs::read_dir(&confirmation_root)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let confirmation: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(confirmation_path).unwrap()).unwrap();
    assert_eq!(confirmation["card_hash"], proposal["card_hash"]);
    assert_eq!(confirmation["identity"]["task_family"], "unknown");
    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);

    let mut known_family = spec.clone();
    known_family["goal"] = serde_json::json!("Create a Quiz");
    let known = server.request("POST", "/api/session-proposals", Some(&known_family));
    assert_eq!(known.status, 200, "{}", known.body);
    assert_eq!(known.json()["identity"]["task_family"], "Quiz");
    assert_eq!(known.json()["identity"]["band_denominator"], 26);
    assert_eq!(known.json()["identity"]["band_rate"], "88%");
    assert_eq!(
        known.json()["identity"]["band_source"],
        "workspace/management/runs/band_summary.md"
    );

    let mut cli_tool = spec.clone();
    cli_tool["profile"] = serde_json::json!("python-cli");
    cli_tool["goal"] = serde_json::json!("Create a CLI tool");
    let accepted = server.request("POST", "/api/session-proposals", Some(&cli_tool));
    assert_eq!(accepted.status, 200, "{}", accepted.body);
    let accepted = accepted.json();
    assert_eq!(accepted["identity"]["profile"], "python-cli");
    assert_eq!(accepted["identity"]["intent"], "create");
    assert_eq!(accepted["identity"]["task_family"], "unknown");
    assert_eq!(accepted["identity"]["band_denominator"], 0);
    assert_eq!(accepted["identity"]["band_rate"], "未計測");
    assert_eq!(
        accepted["identity"]["contract_ref"],
        "docs/cli-profile-contract.md"
    );

    for (profile, goal) in [
        ("nextjs", "Create a Quiz and Breakout game"),
        (
            "python-cli",
            "Create a CLI with 件数・合計・平均 and --pattern",
        ),
        ("nextjs", "Create a schema explorer"),
    ] {
        let mut rejected = spec.clone();
        rejected["profile"] = serde_json::json!(profile);
        rejected["goal"] = serde_json::json!(goal);
        let response = server.request("POST", "/api/session-proposals", Some(&rejected));
        assert_eq!(
            response.status, 422,
            "{profile} / {goal}: {}",
            response.body
        );
        assert_eq!(
            response.json()["code"],
            "trial_request_invalid",
            "{profile} / {goal}: {}",
            response.body
        );
        let message = response.json()["error"].as_str().unwrap().to_string();
        assert!(
            !message.trim_end().ends_with("candidates:"),
            "{profile} / {goal}: {message}"
        );
        assert!(message.contains("retry"), "{profile} / {goal}: {message}");
    }
    server.stop();
}

#[cfg(unix)]
#[test]
fn gate_one_admits_only_the_supported_unmeasured_pairs_and_explains_rejections() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp.path().join("unmeasured-pairs-commandagent");
    write_terminal_cli(&cli);
    let mut server = Server::start(&workspace, &cli);

    let accepted = [
        (
            "python-cli",
            "create",
            "名前を表示する CLI",
            "unknown",
            "docs/cli-profile-contract.md",
            0,
            "未計測",
        ),
        (
            "python-cli",
            "create",
            "件数・合計・平均を表示する CLI",
            "generic",
            "docs/cli-profile-contract.md",
            3,
            "0%",
        ),
        (
            "data",
            "create",
            "CSV を読んで売上を集計してください",
            "unknown",
            "docs/dev/data-profile-contract.md",
            0,
            "未計測",
        ),
        (
            "data",
            "create",
            "sales.csv の移動平均を計算してください",
            "timeseries",
            "docs/dev/data-profile-contract.md",
            6,
            "0%",
        ),
        (
            "data",
            "investigate",
            "売上の数字が合わない原因を調査してください",
            "unknown",
            "docs/investigation-intent-contract.md",
            0,
            "未計測",
        ),
        (
            "nextjs",
            "fix",
            "ボタンの色が反映されない不具合を修正してください",
            "unknown",
            "docs/fix-intent-contract.md",
            0,
            "未計測",
        ),
        (
            "nextjs",
            "fix",
            "コンパイルエラーを修正してください",
            "compile_error_fix",
            "docs/fix-intent-contract.md",
            3,
            "0%",
        ),
        (
            "nextjs",
            "create",
            "家計簿アプリを作ってください",
            "unknown",
            "docs/nextjs-profile-contract.md",
            0,
            "未計測",
        ),
    ];
    for (profile, intent, goal, family, contract_ref, denominator, rate) in accepted {
        let spec = serde_json::json!({
            "goal": goal,
            "profile": profile,
            "intent": intent,
            "provider": "ollama",
            "model": "fixture-executor",
            "planner_provider": "ollama",
            "planner_model": "fixture-planner"
        });
        let response = server.request("POST", "/api/session-proposals", Some(&spec));
        assert_eq!(
            response.status, 200,
            "{profile} × {intent} / {goal}: {}",
            response.body
        );
        let proposal = response.json();
        assert_eq!(
            proposal["identity"]["profile"], profile,
            "{profile} × {intent}"
        );
        assert_eq!(
            proposal["identity"]["intent"], intent,
            "{profile} × {intent}"
        );
        assert_eq!(
            proposal["identity"]["task_family"], family,
            "{profile} × {intent}"
        );
        assert_eq!(
            proposal["identity"]["contract_ref"], contract_ref,
            "{profile} × {intent}"
        );
        assert_eq!(
            proposal["identity"]["band_denominator"], denominator,
            "{profile} × {intent}"
        );
        assert_eq!(
            proposal["identity"]["band_rate"], rate,
            "{profile} × {intent}"
        );
        if family == "unknown" {
            assert_eq!(proposal["identity"]["band_full"], 0, "{profile} × {intent}");
            for field in ["band_arm", "band_measurement", "band_source"] {
                assert_eq!(
                    proposal["identity"][field], "未計測",
                    "{profile} × {intent}: {field}"
                );
            }
            assert_eq!(
                proposal["price"]["source"], "未計測",
                "{profile} × {intent}"
            );
            assert!(
                proposal["card_markdown"]
                    .as_str()
                    .unwrap()
                    .contains("unknown (unknown)"),
                "{profile} × {intent}: {}",
                proposal["card_markdown"]
            );
        }
    }

    for (profile, intent, goal) in [
        (
            "python-cli",
            "fix",
            "wordcount CLI の数え方を修正してください",
        ),
        ("data", "fix", "CSV の読み込みを修正してください"),
        ("generic", "create", "Create a helper script"),
        (
            "community-mini-app",
            "create",
            "Create a small community app",
        ),
        ("nextjs", "investigate", "不具合の原因を調査してください"),
        ("nextjs", "create", "Create a Quiz and Breakout game"),
        (
            "python-cli",
            "create",
            "Create a CLI with 件数・合計・平均 and --pattern",
        ),
    ] {
        let spec = serde_json::json!({
            "goal": goal,
            "profile": profile,
            "intent": intent,
            "provider": "ollama",
            "model": "fixture-executor",
            "planner_provider": "ollama",
            "planner_model": "fixture-planner"
        });
        let response = server.request("POST", "/api/session-proposals", Some(&spec));
        assert_eq!(
            response.status, 422,
            "{profile} × {intent} / {goal}: {}",
            response.body
        );
        let rejected = response.json();
        assert_eq!(
            rejected["code"], "trial_request_invalid",
            "{profile} × {intent} / {goal}: {}",
            response.body
        );
        let message = rejected["error"].as_str().unwrap();
        assert!(
            !message.trim_end().ends_with("candidates:"),
            "{profile} × {intent} / {goal}: {message}"
        );
        assert!(
            !message.contains("candidates: ;"),
            "{profile} × {intent} / {goal}: {message}"
        );
        assert!(
            message.contains("retry"),
            "{profile} × {intent} / {goal}: {message}"
        );
    }
    server.stop();
}

#[cfg(unix)]
#[test]
fn gate_one_explicit_profile_among_two_profile_evidences_proceeds_in_gui() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(workspace.join("app")).unwrap();
    std::fs::write(workspace.join("package.json"), "{}").unwrap();
    std::fs::write(
        workspace.join("app/page.tsx"),
        "export default function Page() {}",
    )
    .unwrap();
    let cli = temp.path().join("explicit-among-two-commandagent");
    write_terminal_cli(&cli);
    let mut server = Server::start(&workspace, &cli);

    let accepted = serde_json::json!({
        "goal": "Create a csv export button",
        "profile": "nextjs",
        "provider": "ollama",
        "model": "fixture-executor",
        "planner_provider": "ollama",
        "planner_model": "fixture-planner"
    });
    let response = server.request("POST", "/api/session-proposals", Some(&accepted));
    assert_eq!(response.status, 200, "{}", response.body);
    let proposal = response.json();
    assert_eq!(proposal["identity"]["profile"], "nextjs");
    assert_eq!(proposal["identity"]["intent"], "create");
    assert_eq!(proposal["identity"]["task_family"], "unknown");

    let contradicted = serde_json::json!({
        "goal": "Create a csv export button",
        "profile": "data",
        "provider": "ollama",
        "model": "fixture-executor",
        "planner_provider": "ollama",
        "planner_model": "fixture-planner"
    });
    let response = server.request("POST", "/api/session-proposals", Some(&contradicted));
    assert_eq!(response.status, 422, "{}", response.body);
    let message = response.json()["error"].as_str().unwrap().to_string();
    assert!(message.contains("work folder"), "{message}");

    let unrelated = serde_json::json!({
        "goal": "Create a csv export button",
        "profile": "ingest",
        "provider": "ollama",
        "model": "fixture-executor",
        "planner_provider": "ollama",
        "planner_model": "fixture-planner"
    });
    let response = server.request("POST", "/api/session-proposals", Some(&unrelated));
    assert_eq!(response.status, 422, "{}", response.body);
    let message = response.json()["error"].as_str().unwrap().to_string();
    assert!(message.contains("work folder"), "{message}");
    server.stop();
}

#[cfg(unix)]
#[test]
fn gate_one_request_profile_mismatch_note_appears_in_gui_card() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(workspace.join("app")).unwrap();
    std::fs::write(workspace.join("package.json"), "{}").unwrap();
    std::fs::write(
        workspace.join("app/page.tsx"),
        "export default function Page() {}",
    )
    .unwrap();
    let cli = temp.path().join("mismatch-note-commandagent");
    write_terminal_cli(&cli);
    let mut server = Server::start(&workspace, &cli);

    let accepted = serde_json::json!({
        "goal": "Create a Python CLI that converts temperatures between Celsius and Fahrenheit",
        "profile": "nextjs",
        "provider": "ollama",
        "model": "fixture-executor",
        "planner_provider": "ollama",
        "planner_model": "fixture-planner"
    });
    let response = server.request("POST", "/api/session-proposals", Some(&accepted));
    assert_eq!(response.status, 200, "{}", response.body);
    let proposal = response.json();
    assert_eq!(proposal["identity"]["profile"], "nextjs");
    let card = proposal["card_markdown"].as_str().unwrap();
    assert!(
        card.contains(
            "依頼の語（cli）は python-cli を示していますが、選ばれたプロファイルは nextjs です。"
        ),
        "{card}"
    );
    server.stop();
}

#[cfg(unix)]
#[test]
fn gate_one_shared_entry_keeps_gui_refusal_text_and_unmeasured_family() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp.path().join("shared-entry-commandagent");
    write_terminal_cli(&cli);
    let mut server = Server::start(&workspace, &cli);

    let refused = serde_json::json!({
        "goal": "Create a Quiz and Breakout game",
        "profile": "nextjs",
        "intent": "create",
        "provider": "ollama",
        "model": "fixture-executor",
        "planner_provider": "ollama",
        "planner_model": "fixture-planner"
    });
    let response = server.request("POST", "/api/session-proposals", Some(&refused));
    assert_eq!(response.status, 422, "{}", response.body);
    let rejected = response.json();
    assert_eq!(
        rejected["code"], "trial_request_invalid",
        "{}",
        response.body
    );
    let message = rejected["error"].as_str().unwrap();
    assert!(
        message.contains("Gate 1 requires one deterministic registered route; candidates:"),
        "{message}"
    );
    assert!(message.contains("nextjs × create × Quiz"), "{message}");
    assert!(message.contains("nextjs × create × Breakout"), "{message}");
    assert!(
        message.contains("keep one family term or remove the family wording, then retry"),
        "{message}"
    );
    assert!(
        !message.contains("Route remains typed unknown"),
        "{message}"
    );

    let accepted = serde_json::json!({
        "goal": "家計簿アプリを作ってください",
        "profile": "nextjs",
        "intent": "create",
        "provider": "ollama",
        "model": "fixture-executor",
        "planner_provider": "ollama",
        "planner_model": "fixture-planner"
    });
    let response = server.request("POST", "/api/session-proposals", Some(&accepted));
    assert_eq!(response.status, 200, "{}", response.body);
    let proposal = response.json();
    assert_eq!(proposal["identity"]["profile"], "nextjs");
    assert_eq!(proposal["identity"]["intent"], "create");
    assert_eq!(proposal["identity"]["task_family"], "unknown");
    assert_eq!(
        proposal["identity"]["contract_ref"],
        "docs/nextjs-profile-contract.md"
    );
    server.stop();
}

#[cfg(unix)]
#[test]
fn gate_one_auto_intent_rejection_names_the_supported_pairs() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp.path().join("auto-intent-rejection-commandagent");
    write_terminal_cli(&cli);
    let mut server = Server::start(&workspace, &cli);

    let spec = serde_json::json!({
        "goal": "wordcount CLI の数え方を修正してください",
        "profile": "python-cli",
        "provider": "ollama",
        "model": "fixture-executor",
        "planner_provider": "ollama",
        "planner_model": "fixture-planner"
    });
    let response = server.request("POST", "/api/session-proposals", Some(&spec));
    assert_eq!(response.status, 422, "{}", response.body);
    let rejected = response.json();
    assert_eq!(
        rejected["code"], "trial_request_invalid",
        "{}",
        response.body
    );
    let message = rejected["error"].as_str().unwrap();
    assert!(
        message.contains(
            "nextjs × create, nextjs × fix, data × create, data × investigate, python-cli × create, ingest × create"
        ),
        "{message}"
    );
    assert!(
        message.contains("change the execution intent to one this profile supports (create)"),
        "{message}"
    );

    let family_spec = serde_json::json!({
        "goal": "Create a CLI schema tool",
        "profile": "python-cli",
        "provider": "ollama",
        "model": "fixture-executor",
        "planner_provider": "ollama",
        "planner_model": "fixture-planner"
    });
    let response = server.request("POST", "/api/session-proposals", Some(&family_spec));
    assert_eq!(response.status, 422, "{}", response.body);
    let rejected = response.json();
    assert_eq!(
        rejected["code"], "trial_request_invalid",
        "{}",
        response.body
    );
    let message = rejected["error"].as_str().unwrap();
    assert!(
        message.contains(
            "Gate 1 found no registered family for `python-cli` × `create`. Remove family terms that do not belong to this profile and intent"
        ),
        "{message}"
    );
    server.stop();
}

#[cfg(unix)]
#[test]
fn gate_one_workspace_profile_conflict_names_the_work_folder() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(workspace.join("app")).unwrap();
    std::fs::write(workspace.join("package.json"), "{}").unwrap();
    std::fs::write(
        workspace.join("app/page.tsx"),
        "export default function Page() {}",
    )
    .unwrap();
    let cli = temp.path().join("workspace-conflict-commandagent");
    write_terminal_cli(&cli);
    let mut server = Server::start(&workspace, &cli);

    let spec = serde_json::json!({
        "goal": "Create a CLI tool",
        "profile": "python-cli",
        "provider": "ollama",
        "model": "fixture-executor",
        "planner_provider": "ollama",
        "planner_model": "fixture-planner"
    });
    let response = server.request("POST", "/api/session-proposals", Some(&spec));
    assert_eq!(response.status, 422, "{}", response.body);
    let rejected = response.json();
    assert_eq!(
        rejected["code"], "trial_request_invalid",
        "{}",
        response.body
    );
    let message = rejected["error"].as_str().unwrap();
    assert!(message.contains("work folder"), "{message}");
    assert!(
        message.contains("Choose another work folder or the matching profile `nextjs`"),
        "{message}"
    );
    assert!(message.contains("`python-cli`"), "{message}");
    assert!(!message.contains("request wording"), "{message}");
    server.stop();
}

#[cfg(unix)]
#[test]
fn selected_think_is_confirmed_and_delegated_only_for_an_ollama_role() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp.path().join("think-commandagent");
    exec_fixture::stage(
        &cli,
        Some(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"${COMMANDAGENT_EVAL_EVENTS%/*}/delegated-args.txt\"\nprintf '%s\\n' '{\"event\":\"tui_command_stop\",\"ok\":true,\"status\":\"completed\",\"assurance_level\":\"full\"}' > \"$COMMANDAGENT_EVAL_EVENTS\"\n",
        ),
        "755",
    );
    let mut server = Server::start(&workspace, &cli);

    let mut spec = session_spec();
    let unspecified = server.request("POST", "/api/session-proposals", Some(&spec));
    assert_eq!(unspecified.status, 200, "{}", unspecified.body);
    spec["think"] = serde_json::json!("high");
    let proposal = server.request("POST", "/api/session-proposals", Some(&spec));
    assert_eq!(proposal.status, 200, "{}", proposal.body);
    let proposal_json = proposal.json();
    assert_eq!(proposal_json["identity"]["pins"]["think"], "high");
    assert_ne!(proposal_json["card_hash"], unspecified.json()["card_hash"]);
    assert!(
        proposal_json["card_markdown"]
            .as_str()
            .unwrap()
            .contains("Ollama thinking: high")
    );

    let mut without_ollama = spec.clone();
    without_ollama["provider"] = serde_json::json!("openai");
    without_ollama["planner_provider"] = serde_json::json!("gemini");
    let rejected = server.request("POST", "/api/session-proposals", Some(&without_ollama));
    assert_eq!(rejected.status, 422, "{}", rejected.body);
    assert_error(
        &rejected,
        "trial_request_invalid",
        "think requires provider or planner_provider to be ollama",
    );

    let mut confirmed = spec;
    confirmed["confirmation_hash"] = proposal_json["card_hash"].clone();
    let created = server.request("POST", "/api/sessions", Some(&confirmed));
    assert_eq!(created.status, 202, "{}", created.body);
    let id = created.json()["id"].as_str().unwrap().to_string();
    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);
    let delegated_args =
        std::fs::read_to_string(runs_dir(&workspace).join(id).join("delegated-args.txt")).unwrap();
    assert!(
        delegated_args
            .lines()
            .any(|argument| argument == "--think=high"),
        "{delegated_args}"
    );
    server.stop();
}

#[cfg(unix)]
#[test]
fn recovery_auto_run_limit_is_hash_bound_validated_and_delegated() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp.path().join("recovery-limit-commandagent");
    exec_fixture::stage(
        &cli,
        Some(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"${COMMANDAGENT_EVAL_EVENTS%/*}/delegated-args.txt\"\nprintf '%s\\n' '{\"event\":\"recovery_plan_auto_run_complete\",\"effective_profile\":\"python-cli\",\"recovery_plan_auto_run_current\":1,\"recovery_plan_auto_runs_used\":1,\"recovery_plan_auto_runs\":1,\"recovery_plan_auto_run_stop_reason\":\"recovery_succeeded\"}' '{\"event\":\"tui_command_stop\",\"effective_profile\":\"python-cli\",\"ok\":true,\"status\":\"completed\",\"assurance_level\":\"full\"}' > \"$COMMANDAGENT_EVAL_EVENTS\"\n",
        ),
        "755",
    );
    let mut server = Server::start(&workspace, &cli);

    let spec = session_spec();
    let omitted = server.request("POST", "/api/session-proposals", Some(&spec));
    assert_eq!(omitted.status, 200, "{}", omitted.body);
    let mut zero = spec.clone();
    zero["recovery_plan_auto_runs"] = serde_json::json!(0);
    let explicit_zero = server.request("POST", "/api/session-proposals", Some(&zero));
    assert_eq!(explicit_zero.status, 200, "{}", explicit_zero.body);
    assert_eq!(
        omitted.json()["card_hash"],
        explicit_zero.json()["card_hash"]
    );

    let mut one = spec.clone();
    one["recovery_plan_auto_runs"] = serde_json::json!(1);
    let proposal = server.request("POST", "/api/session-proposals", Some(&one));
    assert_eq!(proposal.status, 200, "{}", proposal.body);
    let proposal_json = proposal.json();
    assert_ne!(proposal_json["card_hash"], omitted.json()["card_hash"]);
    assert_eq!(proposal_json["identity"]["recovery_plan_auto_runs"], 1);
    assert!(
        proposal_json["card_markdown"]
            .as_str()
            .unwrap()
            .contains("自動実行上限: 1 回")
    );
    assert!(
        proposal_json["card_markdown"]
            .as_str()
            .unwrap()
            .contains("Plan 実行総数の上限: 2 回")
    );
    assert!(
        proposal_json["card_markdown"]
            .as_str()
            .unwrap()
            .contains("時間・コストの上限目安: 単一 Plan 実行の最大 2 倍")
    );

    let mut twenty = spec.clone();
    twenty["recovery_plan_auto_runs"] = serde_json::json!(20);
    let maximum = server.request("POST", "/api/session-proposals", Some(&twenty));
    assert_eq!(maximum.status, 200, "{}", maximum.body);
    assert_eq!(maximum.json()["identity"]["recovery_plan_auto_runs"], 20);

    let mut stale = one.clone();
    stale["confirmation_hash"] = omitted.json()["card_hash"].clone();
    let rejected = server.request("POST", "/api/sessions", Some(&stale));
    assert_eq!(rejected.status, 412, "{}", rejected.body);

    for invalid_value in [
        serde_json::json!(-1),
        serde_json::json!(21),
        serde_json::json!(1.5),
        serde_json::json!("1"),
    ] {
        let mut invalid = spec.clone();
        invalid["recovery_plan_auto_runs"] = invalid_value;
        let rejected = server.request("POST", "/api/session-proposals", Some(&invalid));
        assert!(
            matches!(rejected.status, 400 | 422),
            "unexpected status {}: {}",
            rejected.status,
            rejected.body
        );
    }

    let mut confirmed = one;
    confirmed["confirmation_hash"] = proposal_json["card_hash"].clone();
    let created = server.request("POST", "/api/sessions", Some(&confirmed));
    assert_eq!(created.status, 202, "{}", created.body);
    let id = created.json()["id"].as_str().unwrap().to_string();
    let args_path = runs_dir(&workspace).join(&id).join("delegated-args.txt");
    let delegated_args = gui_wait::wait_for_file_content(
        &gui_wait::SystemClock::new(),
        &args_path,
        "the delegated recovery plan auto-run flag",
        DELEGATED_ARTIFACT_TIMEOUT,
        |args| {
            args.lines()
                .collect::<Vec<_>>()
                .windows(2)
                .any(|pair| pair == ["--recovery-plan-auto-runs", "1"])
        },
    );
    let arguments = delegated_args.lines().collect::<Vec<_>>();
    let flag = arguments
        .iter()
        .position(|argument| *argument == "--recovery-plan-auto-runs")
        .expect("confirmed recovery flag was not delegated");
    assert_eq!(arguments.get(flag + 1), Some(&"1"));
    gui_wait::wait_for(
        &gui_wait::SystemClock::new(),
        "the session recovery_auto_run to record the completed run",
        SESSION_STATE_TIMEOUT,
        || {
            let status = server.request("GET", &format!("/api/sessions/{id}"), None);
            if status.status != 200 {
                return gui_wait::Poll::Failed(format!(
                    "the session probe failed with status {}",
                    status.status
                ));
            }
            let observed = status.json()["recovery_auto_run"].clone();
            if observed
                == serde_json::json!({
                    "current": 1,
                    "used": 1,
                    "limit": 1,
                    "stop_reason": "recovery_succeeded",
                })
            {
                gui_wait::Poll::Ready(())
            } else {
                gui_wait::Poll::Pending(format!("the session recovery_auto_run is {observed}"))
            }
        },
    );
    let status = server.request("GET", &format!("/api/sessions/{id}"), None);
    assert_eq!(status.status, 200, "{}", status.body);
    assert_eq!(
        status.json()["recovery_auto_run"],
        serde_json::json!({
            "current": 1,
            "used": 1,
            "limit": 1,
            "stop_reason": "recovery_succeeded",
        })
    );
    server.stop();
}

#[cfg(unix)]
#[test]
fn gate_four_recovery_run_requires_confirmation_and_executes_exact_frozen_identity() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp.path().join("gui-recovery-commandagent");
    write_recovery_run_cli(&cli);
    let mut server = Server::start(&workspace, &cli);

    let first = launch_fixture_session(&server);
    let first_id = first["id"].as_str().unwrap().to_string();
    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);
    let second = launch_fixture_session(&server);
    let second_id = second["id"].as_str().unwrap().to_string();
    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);

    let proposal = server.request(
        "POST",
        &format!("/api/sessions/{first_id}/recovery-runs"),
        None,
    );
    assert_eq!(proposal.status, 200, "{}", proposal.body);
    let proposal = proposal.json();
    assert_eq!(proposal["confirmation_required"], true);
    assert_eq!(
        proposal["source_plan_path"],
        ".commandagent/plans/recovery.yaml"
    );
    assert_eq!(
        proposal["execution_phases"],
        serde_json::json!(["repair", "verify"])
    );
    assert_eq!(proposal["permission_policy"], "read,write,bash:verify");
    assert_eq!(proposal["automatic_run_budget"], 0);
    assert!(
        proposal["plan_hash"]
            .as_str()
            .unwrap()
            .starts_with("sha256:")
    );
    let first_run_root = runs_dir(&workspace).join(&first_id);
    assert!(!first_run_root.join("recovery-started").exists());

    let hash = proposal["confirmation_hash"].as_str().unwrap();
    let unacknowledged = server.request(
        "POST",
        &format!("/api/sessions/{first_id}/recovery-runs/{hash}"),
        Some(&serde_json::json!({ "acknowledged": false })),
    );
    assert_eq!(unacknowledged.status, 428, "{}", unacknowledged.body);
    assert_eq!(
        unacknowledged.json()["code"],
        "recovery_run_confirmation_required"
    );
    assert!(!first_run_root.join("recovery-started").exists());

    let second_proposal = server.request(
        "POST",
        &format!("/api/sessions/{second_id}/recovery-runs"),
        None,
    );
    assert_eq!(second_proposal.status, 200, "{}", second_proposal.body);
    let second_hash = second_proposal.json()["confirmation_hash"]
        .as_str()
        .unwrap()
        .to_string();

    let confirmed = server.request(
        "POST",
        &format!("/api/sessions/{first_id}/recovery-runs/{hash}"),
        Some(&serde_json::json!({ "acknowledged": true })),
    );
    assert_eq!(confirmed.status, 202, "{}", confirmed.body);
    let confirmed = confirmed.json();
    assert_eq!(confirmed["plan_hash"], proposal["plan_hash"]);
    assert_eq!(confirmed["frozen_plan_path"], proposal["frozen_plan_path"]);
    let generation = confirmed["process_generation"].as_str().unwrap();
    wait_for_path(
        &first_run_root.join("recovery-started"),
        gui_wait::DESCENDANT_READY_TIMEOUT,
    );

    let monitored = server.request("GET", &format!("/api/sessions/{first_id}"), None);
    assert_eq!(monitored.status, 200, "{}", monitored.body);
    assert_eq!(monitored.json()["gate"], "gate_2");
    assert_eq!(monitored.json()["process_generation"], generation);

    let conflicted = server.request(
        "POST",
        &format!("/api/sessions/{second_id}/recovery-runs/{second_hash}"),
        Some(&serde_json::json!({ "acknowledged": true })),
    );
    assert_eq!(conflicted.status, 409, "{}", conflicted.body);
    assert_eq!(conflicted.json()["code"], "trial_workspace_running");

    let session_workspace = workspace
        .join("sessions")
        .join(&first_id)
        .canonicalize()
        .unwrap();
    let source =
        std::fs::read(session_workspace.join(".commandagent/plans/recovery.yaml")).unwrap();
    let frozen =
        std::fs::read(session_workspace.join(proposal["frozen_plan_path"].as_str().unwrap()))
            .unwrap();
    let executed = std::fs::read(first_run_root.join("executed-plan.yaml")).unwrap();
    assert_eq!(source, frozen);
    assert_eq!(frozen, executed);
    assert_eq!(
        proposal["plan_hash"],
        format!("sha256:{:x}", Sha256::digest(&executed))
    );
    let args = std::fs::read_to_string(first_run_root.join("recovery-args.txt")).unwrap();
    let args = args.lines().collect::<Vec<_>>();
    for expected in [
        ["--allow", "read,write,bash:verify"],
        ["--profile", "python-cli"],
        ["--intent", "create"],
        ["--provider", "ollama"],
        ["--model", "fixture-executor"],
        ["--planner-provider", "ollama"],
        ["--planner-model", "fixture-planner"],
    ] {
        assert!(args.windows(2).any(|pair| pair == expected), "{args:?}");
    }
    assert!(
        args.windows(2).any(|pair| {
            pair[0] == "--run-ultra-plan"
                && pair[1]
                    == session_workspace
                        .join(proposal["frozen_plan_path"].as_str().unwrap())
                        .to_string_lossy()
        }),
        "{args:?}"
    );

    let stopped = server.request(
        "POST",
        &format!("/api/sessions/{first_id}/stop"),
        Some(&serde_json::json!({ "generation": generation })),
    );
    assert_eq!(stopped.status, 202, "{}", stopped.body);
    gui_wait::wait_for_stop_evidence(
        &gui_wait::SystemClock::new(),
        &first_run_root.join("events.jsonl"),
        &first_id,
        generation,
        gui_wait::STOP_EVIDENCE_TIMEOUT,
    );
    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);
    server.stop();
}

#[cfg(unix)]
#[test]
fn manual_recovery_run_start_keeps_recovery_proposal_and_follow_up_available_after_force_stop() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp
        .path()
        .join("recovery-run-start-force-stop-commandagent");
    let script = r#"#!/bin/sh
if [ "${1-}" = "--version" ]; then printf 'commandagent 0.1.0 test\n'; exit 0; fi
case " $* " in
  *" --run-ultra-plan "*)
    printf '%s\n' '{"event":"run_start"}' >> "$COMMANDAGENT_EVAL_EVENTS"
    trap '' INT
    sleep 30 &
    child=$!
    printf '%s\n' "$child" > "${COMMANDAGENT_EVAL_EVENTS%/*}/recovery-run.pid"
    wait "$child"
    ;;
  *)
    mkdir -p .commandagent/plans
    printf '%s\n' 'goal: "recover"' 'profile: "python-cli"' 'style: "recovery"' 'intent: "recover"' 'phases:' '  - id: "repair"' '    prompt: "repair"' '  - id: "verify"' '    prompt: "verify"' > .commandagent/plans/recovery.yaml
    printf '%s\n' '{"event":"recovery_prompt_saved","effective_profile":"python-cli","recovery_ultra_plan_path":".commandagent/plans/recovery.yaml","recovery_yaml_exists":true,"recovery_yaml_parse_ok":true,"recovery_command_targets_valid":true}' '{"event":"tui_command_stop","ok":false,"status":"failed","stop_reason":"initial failure cause","effective_profile":"python-cli","assurance_level":"none","recovery_ultra_plan_path":".commandagent/plans/recovery.yaml"}' > "$COMMANDAGENT_EVAL_EVENTS"
    ;;
esac
"#;
    exec_fixture::stage(&cli, Some(script), "755");
    let mut server = Server::start(&workspace, &cli);
    let created = launch_fixture_session(&server);
    let id = created["id"].as_str().unwrap().to_string();
    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);

    let proposal = server.request("POST", &format!("/api/sessions/{id}/recovery-runs"), None);
    assert_eq!(proposal.status, 200, "{}", proposal.body);
    let hash = proposal.json()["confirmation_hash"]
        .as_str()
        .unwrap()
        .to_string();
    let confirmed = server.request(
        "POST",
        &format!("/api/sessions/{id}/recovery-runs/{hash}"),
        Some(&serde_json::json!({ "acknowledged": true })),
    );
    assert_eq!(confirmed.status, 202, "{}", confirmed.body);
    let generation = confirmed.json()["process_generation"]
        .as_str()
        .unwrap()
        .to_string();
    let run_root = runs_dir(&workspace).join(&id);
    let events_path = run_root.join("events.jsonl");
    wait_for_event(&events_path, "run_start", DELEGATED_ARTIFACT_TIMEOUT);
    wait_for_path(
        &run_root.join("recovery-run.pid"),
        gui_wait::DESCENDANT_READY_TIMEOUT,
    );

    let stopped = server.request(
        "POST",
        &format!("/api/sessions/{id}/stop"),
        Some(&serde_json::json!({ "generation": generation })),
    );
    assert_eq!(stopped.status, 202, "{}", stopped.body);
    let events_log = gui_wait::wait_for_stop_evidence(
        &gui_wait::SystemClock::new(),
        &events_path,
        &id,
        &generation,
        gui_wait::STOP_EVIDENCE_TIMEOUT,
    )
    .events_log;
    let parsed = parse_json_lines(&events_log);
    let run_start = parsed
        .iter()
        .position(|event| event["event"] == "run_start")
        .expect("recovery run_start event");
    assert!(
        parsed
            .iter()
            .skip(run_start + 1)
            .all(|event| event["event"] != "tui_command_stop"),
        "force stop left a tui_command_stop after run_start"
    );
    let stop_completed = parsed
        .iter()
        .find(|event| event["event"] == "gui_trial_stop_completed")
        .expect("gui_trial_stop_completed event");
    assert_eq!(stop_completed["forced"], true);
    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);

    let status = server.request("GET", &format!("/api/sessions/{id}"), None);
    assert_eq!(status.status, 200, "{}", status.body);
    let status_json = status.json();
    let explanation = &status_json["failure_explanation"];
    assert!(explanation.is_object(), "{status_json}");
    assert_eq!(explanation["category"], "interrupted");
    let primary_summary = explanation["primary"]["summary"]["value"].as_str().unwrap();
    assert!(
        !primary_summary.contains("initial failure cause"),
        "previous failure cause was shown: {primary_summary}"
    );
    assert!(
        primary_summary.contains("GUI stop grace period expired"),
        "{primary_summary}"
    );
    assert_eq!(
        explanation["technical"]["machine_codes"]["items"][0]["value"],
        "gui_trial_stop_completed"
    );
    assert!(explanation["recovery"]["recovery_plan_path"].is_null());
    assert_eq!(status_json["recovery_plan"]["runnable"], true);
    assert_eq!(status_json["recovery_plan"]["from_previous_run"], true);
    assert_eq!(
        status_json["recovery_plan"]["path"]["value"],
        ".commandagent/plans/recovery.yaml"
    );
    assert!(
        status_json["recovery_plan"]["previous_run_notice"]["ja"]
            .as_str()
            .unwrap()
            .contains("前回の実行")
    );
    assert!(
        status_json["recovery_plan"]["previous_run_notice"]["en"]
            .as_str()
            .unwrap()
            .contains("previous execution")
    );

    let recovery_proposal =
        server.request("POST", &format!("/api/sessions/{id}/recovery-runs"), None);
    assert_eq!(recovery_proposal.status, 200, "{}", recovery_proposal.body);
    let follow_up = server.request(
        "POST",
        &format!("/api/sessions/{id}/directives"),
        Some(&serde_json::json!({ "directive": "Retry with a narrower change" })),
    );
    assert_eq!(follow_up.status, 200, "{}", follow_up.body);
    server.stop();
}

#[cfg(unix)]
#[test]
fn recovery_failure_without_a_new_plan_keeps_the_previous_runnable_plan_but_shows_the_current_cause()
 {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp.path().join("recovery-no-new-plan-commandagent");
    let script = r#"#!/bin/sh
if [ "${1-}" = "--version" ]; then printf 'commandagent 0.1.0 test\n'; exit 0; fi
case " $* " in
  *" --run-ultra-plan "*)
    printf '%s\n' '{"event":"run_start"}' '{"event":"tui_command_stop","ok":false,"status":"failed","effective_profile":"python-cli","assurance_level":"none","stop_reason":"recovery attempt failed"}' >> "$COMMANDAGENT_EVAL_EVENTS"
    ;;
  *)
    mkdir -p .commandagent/plans
    printf '%s\n' 'goal: "recover"' 'profile: "python-cli"' 'style: "recovery"' 'intent: "recover"' 'phases:' '  - id: "repair"' '    prompt: "repair"' '  - id: "verify"' '    prompt: "verify"' > .commandagent/plans/recovery.yaml
    printf '%s\n' '{"event":"recovery_prompt_saved","effective_profile":"python-cli","recovery_ultra_plan_path":".commandagent/plans/recovery.yaml","recovery_yaml_exists":true,"recovery_yaml_parse_ok":true,"recovery_command_targets_valid":true}' '{"event":"tui_command_stop","ok":false,"status":"failed","stop_reason":"initial failure cause","effective_profile":"python-cli","assurance_level":"none","recovery_ultra_plan_path":".commandagent/plans/recovery.yaml"}' > "$COMMANDAGENT_EVAL_EVENTS"
    ;;
esac
"#;
    exec_fixture::stage(&cli, Some(script), "755");
    let mut server = Server::start(&workspace, &cli);
    let created = launch_fixture_session(&server);
    let id = created["id"].as_str().unwrap().to_string();
    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);

    let proposal = server.request("POST", &format!("/api/sessions/{id}/recovery-runs"), None);
    assert_eq!(proposal.status, 200, "{}", proposal.body);
    let hash = proposal.json()["confirmation_hash"]
        .as_str()
        .unwrap()
        .to_string();
    let confirmed = server.request(
        "POST",
        &format!("/api/sessions/{id}/recovery-runs/{hash}"),
        Some(&serde_json::json!({ "acknowledged": true })),
    );
    assert_eq!(confirmed.status, 202, "{}", confirmed.body);
    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);

    let status = server.request("GET", &format!("/api/sessions/{id}"), None);
    assert_eq!(status.status, 200, "{}", status.body);
    let status_json = status.json();
    let explanation = &status_json["failure_explanation"];
    assert!(explanation.is_object(), "{status_json}");
    let primary_summary = explanation["primary"]["summary"]["value"].as_str().unwrap();
    assert_eq!(primary_summary, "recovery attempt failed");
    assert!(!primary_summary.contains("initial failure cause"));
    assert!(explanation["recovery"]["recovery_plan_path"].is_null());
    assert_eq!(status_json["recovery_plan"]["runnable"], true);
    assert_eq!(status_json["recovery_plan"]["from_previous_run"], true);
    assert_eq!(
        status_json["recovery_plan"]["path"]["value"],
        ".commandagent/plans/recovery.yaml"
    );
    assert!(
        status_json["recovery_plan"]["previous_run_notice"]["ja"]
            .as_str()
            .unwrap()
            .contains("前回の実行")
    );
    let recovery_proposal =
        server.request("POST", &format!("/api/sessions/{id}/recovery-runs"), None);
    assert_eq!(recovery_proposal.status, 200, "{}", recovery_proposal.body);
    server.stop();
}

#[cfg(unix)]
#[test]
fn recovery_plan_runnable_matches_recovery_proposal_api_for_each_state() {
    let recovery_prompt = r#"{"event":"recovery_prompt_saved","effective_profile":"python-cli","recovery_ultra_plan_path":".commandagent/plans/recovery.yaml","recovery_yaml_exists":true,"recovery_yaml_parse_ok":true,"recovery_command_targets_valid":true}"#;
    let failed_stop = r#"{"event":"tui_command_stop","ok":false,"status":"failed","effective_profile":"python-cli","assurance_level":"none","stop_reason":"failed","recovery_ultra_plan_path":".commandagent/plans/recovery.yaml"}"#;
    let failed_stop_no_plan = r#"{"event":"tui_command_stop","ok":false,"status":"failed","effective_profile":"python-cli","assurance_level":"none","stop_reason":"failed"}"#;
    let run_start = r#"{"event":"run_start"}"#;
    let gui_stop = r#"{"event":"gui_trial_stop_completed","status":"interrupted","forced":true,"ok":false,"stop_reason":"GUI stop grace period expired; the delegated process group was forcibly terminated"}"#;
    let auto_start = r#"{"event":"recovery_plan_auto_run_start","recovery_plan_auto_run_current":1,"recovery_ultra_plan_path":".commandagent/plans/recovery.yaml"}"#;
    let treatment_promoted = r#"{"event":"recovery_treatment_promoted","recovery_plan_auto_run_current":1,"reason":"verified"}"#;
    let promotion_promoted = r#"{"event":"recovery_promotion_decision","recovery_plan_auto_run_current":1,"decision":"promoted","reason":"verified"}"#;
    let control_retained = r#"{"event":"recovery_control_retained","recovery_plan_auto_run_current":1,"reason":"rejected"}"#;
    let promotion_rejected = r#"{"event":"recovery_promotion_decision","recovery_plan_auto_run_current":1,"decision":"rejected","reason":"rejected"}"#;
    let directive_proposed = r#"{"event":"human_directive_proposed"}"#;
    let continuation_started = r#"{"event":"human_directive_continuation_started"}"#;
    let tui_start = r#"{"event":"tui_command_start"}"#;
    let auto_complete_success = r#"{"event":"recovery_plan_auto_run_complete","effective_profile":"python-cli","recovery_plan_auto_run_current":1,"recovery_plan_auto_runs_used":1,"recovery_plan_auto_runs":1,"recovery_plan_auto_run_stop_reason":"recovery_succeeded"}"#;
    let completed_full_stop = r#"{"event":"tui_command_stop","ok":true,"status":"completed","effective_profile":"python-cli","assurance_level":"full","release_gate_status":"pass","final_acceptance_status":"full_success","stop_reason":"completed"}"#;
    let completed_static_stop = r#"{"event":"tui_command_stop","ok":true,"status":"completed","effective_profile":"python-cli","assurance_level":"static","release_gate_status":"not_applicable","final_acceptance_status":"static","stop_reason":"completed"}"#;
    let valid_plan = [
        r#"goal: "recover""#,
        r#"profile: "python-cli""#,
        r#"style: "recovery""#,
        r#"intent: "recover""#,
        r#"phases:"#,
        r#"  - id: "repair""#,
        r#"    prompt: "repair""#,
        r#"  - id: "verify""#,
        r#"    prompt: "verify""#,
    ];
    let scenarios: Vec<(&str, Vec<&str>, Vec<&str>, u16)> = vec![
        (
            "first_failure",
            vec![recovery_prompt, failed_stop],
            valid_plan.to_vec(),
            200,
        ),
        (
            "recovery_failed_without_new_plan",
            vec![recovery_prompt, failed_stop, run_start, failed_stop_no_plan],
            valid_plan.to_vec(),
            200,
        ),
        (
            "force_stopped_recovery",
            vec![recovery_prompt, failed_stop, run_start, gui_stop],
            valid_plan.to_vec(),
            200,
        ),
        (
            "adoption_confirmed",
            vec![
                recovery_prompt,
                auto_start,
                treatment_promoted,
                promotion_promoted,
                failed_stop,
            ],
            valid_plan.to_vec(),
            200,
        ),
        (
            "follow_up_failed_without_new_plan",
            vec![
                recovery_prompt,
                failed_stop,
                continuation_started,
                failed_stop_no_plan,
            ],
            valid_plan.to_vec(),
            200,
        ),
        (
            "adoption_pending",
            vec![recovery_prompt, auto_start, failed_stop],
            valid_plan.to_vec(),
            409,
        ),
        (
            "adoption_rejected",
            vec![
                recovery_prompt,
                auto_start,
                control_retained,
                promotion_rejected,
                failed_stop,
            ],
            valid_plan.to_vec(),
            409,
        ),
        (
            "follow_up_waiting_for_confirmation",
            vec![recovery_prompt, failed_stop, directive_proposed],
            valid_plan.to_vec(),
            409,
        ),
        (
            "follow_up_running",
            vec![recovery_prompt, failed_stop],
            valid_plan.to_vec(),
            409,
        ),
        (
            "follow_up_force_stopped",
            vec![
                recovery_prompt,
                failed_stop,
                continuation_started,
                tui_start,
                gui_stop,
            ],
            valid_plan.to_vec(),
            409,
        ),
        (
            "recovery_succeeded",
            vec![
                recovery_prompt,
                auto_start,
                treatment_promoted,
                promotion_promoted,
                auto_complete_success,
                completed_full_stop,
            ],
            valid_plan.to_vec(),
            409,
        ),
        (
            "success_but_static",
            vec![recovery_prompt, completed_static_stop],
            valid_plan.to_vec(),
            422,
        ),
        (
            "no_plan",
            vec![failed_stop_no_plan],
            valid_plan.to_vec(),
            422,
        ),
        (
            "invalid_plan",
            vec![recovery_prompt, failed_stop],
            vec!["not a valid plan"],
            422,
        ),
        (
            "no_phase",
            vec![recovery_prompt, failed_stop],
            vec![r#"goal: "recover""#, r#"profile: "python-cli""#],
            422,
        ),
    ];
    let temp = tempfile::tempdir().unwrap();
    for (name, events, plan_lines, expected_status) in scenarios {
        let case_root = temp.path().join(name);
        let workspace = case_root.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let cli = case_root.join("scenario-commandagent");
        let script = recovery_scenario_script(&events, &plan_lines);
        exec_fixture::stage(&cli, Some(&script), "755");
        let mut server = Server::start(&workspace, &cli);
        let created = launch_fixture_session(&server);
        let id = created["id"].as_str().unwrap().to_string();
        wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);
        if name == "follow_up_running" {
            let events_path = runs_dir(&workspace).join(&id).join("events.jsonl");
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&events_path)
                .unwrap();
            writeln!(file, "{continuation_started}").unwrap();
            writeln!(file, "{tui_start}").unwrap();
        }
        let status = server.request("GET", &format!("/api/sessions/{id}"), None);
        assert_eq!(status.status, 200, "{name}: {}", status.body);
        let status_json = status.json();
        let runnable = status_json["recovery_plan"]["runnable"]
            .as_bool()
            .unwrap_or_else(|| panic!("{name}: missing runnable in {status_json}"));
        let proposal = server.request("POST", &format!("/api/sessions/{id}/recovery-runs"), None);
        assert_eq!(
            proposal.status, expected_status,
            "{name}: {}",
            proposal.body
        );
        assert_eq!(
            runnable,
            proposal.status == 200,
            "{name}: runnable={runnable}, proposal={} {}",
            proposal.status,
            proposal.body
        );
        server.stop();
    }
}

#[test]
fn gui_run_record_summary_uses_the_known_workspace_and_reports_unrecorded_changed_files() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let events_path = runs_dir(&workspace)
        .join("0198b9c8-fab8-7000-8000-000000000150")
        .join("events.jsonl");
    std::fs::create_dir_all(events_path.parent().unwrap()).unwrap();
    std::fs::write(
        &events_path,
        "{\"event\":\"tui_command_stop\",\"ok\":true,\"status\":\"completed\"}\n",
    )
    .unwrap();

    commandagent::eval_events::write_run_summary(Some(&events_path), "Status: completed");

    let summary =
        std::fs::read_to_string(events_path.parent().unwrap().join("summary.md")).unwrap();
    let unrecorded = summary.contains("- 変更ファイル: 未記録")
        || summary.contains("- Changed files: not recorded");
    assert!(unrecorded, "{summary}");
    assert!(!summary.contains("- 変更ファイル: 0"), "{summary}");
    assert!(!summary.contains("- Changed files: 0"), "{summary}");
}

#[cfg(unix)]
#[test]
fn recovery_run_rejects_stale_drift_pending_directive_and_treatment_rejection() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp.path().join("gui-recovery-rejections-commandagent");
    write_recovery_run_cli(&cli);
    let mut server = Server::start(&workspace, &cli);

    let drifted = launch_fixture_session(&server);
    let drifted_id = drifted["id"].as_str().unwrap().to_string();
    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);
    let proposal = server.request(
        "POST",
        &format!("/api/sessions/{drifted_id}/recovery-runs"),
        None,
    );
    assert_eq!(proposal.status, 200, "{}", proposal.body);
    let hash = proposal.json()["confirmation_hash"]
        .as_str()
        .unwrap()
        .to_string();
    std::fs::write(
        workspace
            .join("sessions")
            .join(&drifted_id)
            .join(".commandagent/plans/recovery.yaml"),
        "goal: changed\nphases:\n  - id: repair\n    prompt: changed\n",
    )
    .unwrap();
    let rejected = server.request(
        "POST",
        &format!("/api/sessions/{drifted_id}/recovery-runs/{hash}"),
        Some(&serde_json::json!({ "acknowledged": true })),
    );
    assert_eq!(rejected.status, 409, "{}", rejected.body);
    assert_eq!(rejected.json()["code"], "recovery_run_drift");

    let pending = launch_fixture_session(&server);
    let pending_id = pending["id"].as_str().unwrap().to_string();
    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);
    let older = server.request(
        "POST",
        &format!("/api/sessions/{pending_id}/recovery-runs"),
        None,
    );
    let older_hash = older.json()["confirmation_hash"]
        .as_str()
        .unwrap()
        .to_string();
    let current = server.request(
        "POST",
        &format!("/api/sessions/{pending_id}/recovery-runs"),
        None,
    );
    assert_eq!(current.status, 200, "{}", current.body);
    let current_hash = current.json()["confirmation_hash"]
        .as_str()
        .unwrap()
        .to_string();
    let stale = server.request(
        "POST",
        &format!("/api/sessions/{pending_id}/recovery-runs/{older_hash}"),
        Some(&serde_json::json!({ "acknowledged": true })),
    );
    assert_eq!(stale.status, 412, "{}", stale.body);
    assert_eq!(stale.json()["code"], "recovery_run_stale");
    let directive = server.request(
        "POST",
        &format!("/api/sessions/{pending_id}/directives"),
        Some(&serde_json::json!({ "directive": "Preserve the public behavior" })),
    );
    assert_eq!(directive.status, 200, "{}", directive.body);
    let pending_rejected = server.request(
        "POST",
        &format!("/api/sessions/{pending_id}/recovery-runs/{current_hash}"),
        Some(&serde_json::json!({ "acknowledged": true })),
    );
    assert_eq!(pending_rejected.status, 409, "{}", pending_rejected.body);
    assert_eq!(pending_rejected.json()["code"], "trial_session_conflict");

    let treatment = launch_fixture_session(&server);
    let treatment_id = treatment["id"].as_str().unwrap().to_string();
    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);
    let events = runs_dir(&workspace)
        .join(&treatment_id)
        .join("events.jsonl");
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&events)
        .unwrap();
    writeln!(file, "{{\"event\":\"recovery_plan_auto_run_start\"}}").unwrap();
    writeln!(
        file,
        "{{\"event\":\"recovery_control_retained\",\"reason\":\"contract failed\"}}"
    )
    .unwrap();
    writeln!(file, "{{\"event\":\"recovery_promotion_decision\",\"decision\":\"rejected\",\"reason\":\"contract failed\"}}").unwrap();
    writeln!(file, "{{\"event\":\"tui_command_stop\",\"ok\":false,\"status\":\"failed\",\"effective_profile\":\"python-cli\",\"assurance_level\":\"none\"}}").unwrap();
    drop(file);
    let treatment_status = server.request("GET", &format!("/api/sessions/{treatment_id}"), None);
    assert_eq!(treatment_status.status, 200, "{}", treatment_status.body);
    let treatment_json = treatment_status.json();
    let resolution = &treatment_json["failure_explanation"]["recovery"]["resolution"];
    assert_eq!(resolution["treatment_promotion_status"], "rejected");
    assert_eq!(
        resolution["treatment_rejection_reason"]["value"],
        "contract failed"
    );
    assert_eq!(resolution["control_retained"], true);
    assert_eq!(resolution["effective_artifact_source"], "control");
    assert_eq!(treatment_json["recovery_plan"]["runnable"], false);
    let treatment_rejected = server.request(
        "POST",
        &format!("/api/sessions/{treatment_id}/recovery-runs"),
        None,
    );
    assert_eq!(
        treatment_rejected.status, 409,
        "{}",
        treatment_rejected.body
    );
    assert_eq!(
        treatment_rejected.json()["code"],
        "recovery_treatment_rejected"
    );
    assert!(treatment_rejected.body.contains("contract failed"));
    server.stop();
}

#[cfg(unix)]
#[test]
fn trial_session_paths_follow_configured_auth_and_remain_confined() {
    use std::os::unix::fs::symlink;

    const AVAILABLE_ID: &str = "018f0e32-7b80-7000-8000-000000000080";
    const MISSING_ID: &str = "018f0e32-7b80-7000-8000-000000000081";
    const SYMLINK_ID: &str = "018f0e32-7b80-7000-8000-000000000082";
    const OUTSIDE_ID: &str = "018f0e32-7b80-7000-8000-000000000083";
    const RUN_SYMLINK_ID: &str = "018f0e32-7b80-7000-8000-000000000084";

    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let runs_root = runs_dir(&workspace);
    let sessions_root = workspace.join("sessions");
    std::fs::create_dir_all(&runs_root).unwrap();
    std::fs::create_dir_all(&sessions_root).unwrap();
    for id in [AVAILABLE_ID, MISSING_ID, SYMLINK_ID, OUTSIDE_ID] {
        std::fs::create_dir(runs_root.join(id)).unwrap();
    }
    std::fs::create_dir(sessions_root.join(AVAILABLE_ID)).unwrap();

    let in_root_target = sessions_root.join("real-directory");
    std::fs::create_dir(&in_root_target).unwrap();
    symlink(&in_root_target, sessions_root.join(SYMLINK_ID)).unwrap();
    let outside_workspace = temp.path().join("outside-workspace");
    std::fs::create_dir(&outside_workspace).unwrap();
    symlink(&outside_workspace, sessions_root.join(OUTSIDE_ID)).unwrap();
    let outside_run = temp.path().join("outside-run");
    std::fs::create_dir(&outside_run).unwrap();
    symlink(&outside_run, runs_root.join(RUN_SYMLINK_ID)).unwrap();

    let mut server = Server::start(
        &workspace,
        std::path::Path::new(env!("CARGO_BIN_EXE_commandagent")),
    );
    let canonical_workspace = workspace.canonicalize().unwrap();
    let available_path = format!("/api/sessions/{AVAILABLE_ID}/paths");
    let unauthorized = server.request_without_access("GET", &available_path, None);
    assert_eq!(unauthorized.status, 401, "{}", unauthorized.body);
    assert!(
        !unauthorized
            .body
            .contains(canonical_workspace.to_string_lossy().as_ref())
    );
    let wrong_token = server.request_with_access(
        "GET",
        &available_path,
        None,
        Some("commandagent-gui-test-token-wrong-000000000001"),
        None,
    );
    assert_eq!(wrong_token.status, 401, "{}", wrong_token.body);

    let available = server.request("GET", &available_path, None);
    assert_eq!(available.status, 200, "{}", available.body);
    assert_eq!(available.header("cache-control"), Some("private, no-store"));
    assert_eq!(
        available.json()["working_directory"],
        serde_json::json!({
            "path": canonical_workspace.join("sessions").join(AVAILABLE_ID).to_string_lossy(),
            "state": "available"
        })
    );

    let missing = server.request("GET", &format!("/api/sessions/{MISSING_ID}/paths"), None);
    assert_eq!(missing.status, 200, "{}", missing.body);
    assert_eq!(missing.json()["working_directory"]["state"], "missing");

    let invalid = server.request("GET", "/api/sessions/not-a-uuid/paths", None);
    assert_eq!(invalid.status, 404, "{}", invalid.body);
    let traversal = server.request("GET", "/api/sessions/%2E%2E/paths", None);
    assert!(
        matches!(traversal.status, 400 | 404),
        "{}: {}",
        traversal.status,
        traversal.body
    );
    for id in [SYMLINK_ID, OUTSIDE_ID, RUN_SYMLINK_ID] {
        let rejected = server.request("GET", &format!("/api/sessions/{id}/paths"), None);
        assert_eq!(rejected.status, 404, "{id}: {}", rejected.body);
        assert!(
            !rejected
                .body
                .contains(temp.path().to_string_lossy().as_ref())
        );
    }
    server.stop();

    let mut unauthenticated_server = Server::start_without_trial_token(
        &workspace,
        std::path::Path::new(env!("CARGO_BIN_EXE_commandagent")),
    );
    let unauthenticated_paths =
        unauthenticated_server.request_without_access("GET", &available_path, None);
    assert_eq!(
        unauthenticated_paths.status, 200,
        "{}",
        unauthenticated_paths.body
    );
    assert_eq!(
        unauthenticated_paths.header("cache-control"),
        Some("private, no-store")
    );
    assert_eq!(
        unauthenticated_paths.json()["working_directory"],
        serde_json::json!({
            "path": canonical_workspace.join("sessions").join(AVAILABLE_ID).to_string_lossy(),
            "state": "available"
        })
    );
    unauthenticated_server.stop();
}

#[cfg(unix)]
#[test]
fn trial_session_files_are_authenticated_confined_and_bounded() {
    use std::os::unix::fs::symlink;

    const SESSION_ID: &str = "018f0e32-7b80-7000-8000-000000000070";
    const ALIAS_SESSION_ID: &str = "018f0e32-7b80-7000-8000-000000000071";

    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let run_root = workspace.join(".anvil/runs").join(SESSION_ID);
    std::fs::create_dir_all(run_root.join("evidence")).unwrap();
    std::fs::write(
        run_root.join("summary.md"),
        format!(
            "# Trial summary\nfailed honestly in {}\n",
            workspace.display()
        ),
    )
    .unwrap();
    std::fs::write(
        run_root.join("evidence/acceptance.txt"),
        "acceptance details\n",
    )
    .unwrap();
    std::fs::write(run_root.join("oversized.txt"), vec![b'x'; 1_048_577]).unwrap();
    std::fs::write(workspace.join("outside.txt"), "outside\n").unwrap();
    symlink(
        run_root.join("summary.md"),
        run_root.join("summary-link.md"),
    )
    .unwrap();
    symlink(
        &run_root,
        workspace.join(".anvil/runs").join(ALIAS_SESSION_ID),
    )
    .unwrap();
    for index in 0..260 {
        std::fs::write(
            run_root.join(format!("evidence/artifact-{index:03}.txt")),
            format!("artifact {index}\n"),
        )
        .unwrap();
    }

    let events_path = run_root.join("events.jsonl");
    let mut events = std::fs::File::create(&events_path).unwrap();
    let padding = "x".repeat(4_040);
    for index in 0..1_040 {
        writeln!(
            events,
            "{{\"event\":\"progress\",\"index\":{index},\"padding\":\"{padding}\"}}"
        )
        .unwrap();
    }
    writeln!(
        events,
        "{}",
        serde_json::json!({
            "event": "penultimate",
            "workspace_root": workspace.to_string_lossy()
        })
    )
    .unwrap();
    writeln!(events, "{{\"event\":\"terminal\"}}").unwrap();
    drop(events);
    assert!(std::fs::metadata(&events_path).unwrap().len() > 4 * 1024 * 1024);

    let mut server = Server::start(
        &workspace,
        std::path::Path::new(env!("CARGO_BIN_EXE_commandagent")),
    );
    let artifacts_path = format!("/api/sessions/{SESSION_ID}/artifacts");
    let events_endpoint = format!("/api/sessions/{SESSION_ID}/events?tail=2");

    let unauthorized = server.request_without_access("GET", &artifacts_path, None);
    assert_eq!(unauthorized.status, 401, "{}", unauthorized.body);
    let unauthorized_events = server.request_without_access("GET", &events_endpoint, None);
    assert_eq!(
        unauthorized_events.status, 401,
        "{}",
        unauthorized_events.body
    );

    let listing =
        server.request_with_access("GET", &artifacts_path, None, Some(TEST_TRIAL_TOKEN), None);
    assert_eq!(listing.status, 200, "{}", listing.body);
    let listing: serde_json::Value = serde_json::from_str(&listing.body).unwrap();
    assert_eq!(listing.as_array().unwrap().len(), 256);
    assert!(listing.as_array().unwrap().iter().all(|entry| {
        entry["path"].as_str() != Some("summary-link.md")
            && entry["path"]
                .as_str()
                .is_some_and(|path| !path.starts_with('/'))
    }));

    let summary = server.request("GET", &format!("{artifacts_path}?path=summary.md"), None);
    assert_eq!(summary.status, 200, "{}", summary.body);
    let summary: serde_json::Value = serde_json::from_str(&summary.body).unwrap();
    assert_eq!(summary["path"], "summary.md");
    assert_eq!(
        summary["content"],
        "# Trial summary\nfailed honestly in <execution-root>\n"
    );

    let traversal = server.request(
        "GET",
        &format!("{artifacts_path}?path=%2E%2E%2Foutside.txt"),
        None,
    );
    assert_eq!(traversal.status, 404, "{}", traversal.body);
    let symlink_read = server.request(
        "GET",
        &format!("{artifacts_path}?path=summary-link.md"),
        None,
    );
    assert_eq!(symlink_read.status, 404, "{}", symlink_read.body);
    let oversized = server.request("GET", &format!("{artifacts_path}?path=oversized.txt"), None);
    assert_eq!(oversized.status, 413, "{}", oversized.body);
    assert_eq!(oversized.json()["code"], "resource_too_large");

    let tail =
        server.request_with_access("GET", &events_endpoint, None, Some(TEST_TRIAL_TOKEN), None);
    assert_eq!(tail.status, 200, "{}", tail.body);
    let tail: serde_json::Value = serde_json::from_str(&tail.body).unwrap();
    assert_eq!(tail["path"], "events.jsonl");
    assert_eq!(
        tail["content"],
        "{\"event\":\"penultimate\",\"workspace_root\":\"<execution-root>\"}\n{\"event\":\"terminal\"}\n"
    );
    let excessive_tail = server.request(
        "GET",
        &format!("/api/sessions/{SESSION_ID}/events?tail=2001"),
        None,
    );
    assert_eq!(excessive_tail.status, 422, "{}", excessive_tail.body);
    assert_eq!(excessive_tail.json()["code"], "trial_request_invalid");
    let invalid_id = server.request("GET", "/api/sessions/not-a-uuid/events?tail=2", None);
    assert_eq!(invalid_id.status, 404, "{}", invalid_id.body);
    let aliased_run = server.request(
        "GET",
        &format!("/api/sessions/{ALIAS_SESSION_ID}/artifacts"),
        None,
    );
    assert_eq!(aliased_run.status, 404, "{}", aliased_run.body);

    let management_runs = server.request_without_access("GET", "/api/runs", None);
    assert_eq!(management_runs.status, 200, "{}", management_runs.body);
    server.stop();
}

#[cfg(unix)]
#[test]
fn trial_session_files_reject_a_symlinked_runtime_root() {
    use std::os::unix::fs::symlink;

    const SESSION_ID: &str = "018f0e32-7b80-7000-8000-000000000072";

    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let external_anvil = temp.path().join("external-anvil");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(external_anvil.join("runs").join(SESSION_ID)).unwrap();
    std::fs::write(
        external_anvil
            .join("runs")
            .join(SESSION_ID)
            .join("summary.md"),
        "must remain outside the readable boundary\n",
    )
    .unwrap();
    symlink(&external_anvil, workspace.join(".anvil")).unwrap();

    let mut server = Server::start(
        &workspace,
        std::path::Path::new(env!("CARGO_BIN_EXE_commandagent")),
    );
    let response = server.request(
        "GET",
        &format!("/api/sessions/{SESSION_ID}/artifacts?path=summary.md"),
        None,
    );
    assert_eq!(response.status, 404, "{}", response.body);
    server.stop();
}

#[cfg(unix)]
const REBINDING_RUN_ID: &str = "rebinding-run-503";
#[cfg(unix)]
const REBINDING_EVIDENCE: &str = "REBINDING-EVIDENCE-BODY-503";
#[cfg(unix)]
const REBINDING_ATTACKER: &str = "attacker.example";

#[cfg(unix)]
fn rebinding_fixture() -> (tempfile::TempDir, tempfile::TempDir) {
    let repository = tempfile::tempdir().unwrap();
    let run_root = repository
        .path()
        .join("workspace/management/runs")
        .join(REBINDING_RUN_ID);
    std::fs::create_dir_all(run_root.join("evidence")).unwrap();
    std::fs::write(
        run_root.join("uat-report.md"),
        "# Acceptance\n\nStatus: FULL 1/1 (2026-09-30)\n",
    )
    .unwrap();
    std::fs::write(
        run_root.join("evidence/secret.txt"),
        format!("{REBINDING_EVIDENCE}\n"),
    )
    .unwrap();
    let workspace = tempfile::tempdir().unwrap();
    (repository, workspace)
}

#[cfg(unix)]
fn start_rebinding_server(
    repository: &std::path::Path,
    workspace: &std::path::Path,
    authenticated: bool,
    base_path: &str,
    environment: &[(&str, &str)],
) -> Server {
    let static_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("gui/out");
    Server::start_with_repository_root_and_env(
        Some(workspace),
        std::path::Path::new(env!("CARGO_BIN_EXE_commandagent")),
        authenticated,
        repository,
        StaticExport::new(&static_root, base_path).with_provider_hosts(ProviderHosts {
            ollama: "http://127.0.0.1:9",
            lm_studio: "http://127.0.0.1:9",
        }),
        None,
        environment,
    )
}

#[cfg(unix)]
fn assert_error_body_has_no_leak(response: &HttpResponse, code: &str, leaked: &[&str]) {
    assert_eq!(response.status, 403, "{}", response.body);
    let body = response.json();
    assert_eq!(body["code"], code, "{}", response.body);
    assert!(
        body["error"]
            .as_str()
            .is_some_and(|error| !error.is_empty()),
        "{}",
        response.body
    );
    assert_eq!(
        body.as_object().map(|object| object.len()),
        Some(2),
        "unexpected error schema: {}",
        response.body
    );
    for needle in leaked {
        assert!(
            !response.body.contains(needle),
            "response leaked {needle}: {}",
            response.body
        );
    }
}

#[cfg(unix)]
fn assert_host_forbidden(response: &HttpResponse, leaked: &[&str]) {
    assert_error_body_has_no_leak(response, "trial_host_not_allowed", leaked);
}

#[cfg(unix)]
fn assert_origin_forbidden(response: &HttpResponse, leaked: &[&str]) {
    assert_error_body_has_no_leak(response, "trial_origin_not_allowed", leaked);
}

/// Rows 1-9, 18-22: a DNS-rebinding pair is refused while the sanctioned
/// loopback authorities keep working with token authentication off.
#[cfg(unix)]
#[test]
fn rebinding_host_and_origin_are_rejected_for_reads_and_mutations_auth_off() {
    let (repository, workspace) = rebinding_fixture();
    let mut server = start_rebinding_server(repository.path(), workspace.path(), false, "/", &[]);
    let port = server.port;
    let attacker_host = format!("{REBINDING_ATTACKER}:{port}");
    let attacker_origin = format!("http://{REBINDING_ATTACKER}:{port}");
    let loopback_host = format!("127.0.0.1:{port}");
    let loopback_origin = format!("http://127.0.0.1:{port}");
    let spec = session_spec();
    let session_id = "018f0e32-7b80-7000-8000-000000000050";

    // Row 1: run index read.
    let row1 = server.request_with_host(
        "GET",
        "/api/runs",
        None,
        None,
        Some(&attacker_origin),
        &attacker_host,
        &[],
    );
    assert_host_forbidden(&row1, &[REBINDING_RUN_ID, REBINDING_EVIDENCE]);

    // Row 2: evidence body read.
    let row2 = server.request_with_host(
        "GET",
        &format!("/api/runs/{REBINDING_RUN_ID}/evidence?path=evidence/secret.txt"),
        None,
        None,
        Some(&attacker_origin),
        &attacker_host,
        &[],
    );
    assert_host_forbidden(&row2, &[REBINDING_EVIDENCE]);

    // Row 3: sessions and trial-workspace reads.
    for path in ["/api/sessions", "/api/trial-workspace"] {
        let response = server.request_with_host(
            "GET",
            path,
            None,
            None,
            Some(&attacker_origin),
            &attacker_host,
            &[],
        );
        assert_host_forbidden(&response, &[REBINDING_RUN_ID, REBINDING_EVIDENCE]);
    }

    // Row 4: Gate 1 proposal must not return a card hash.
    let row4 = server.request_with_host(
        "POST",
        "/api/session-proposals",
        Some(&spec),
        None,
        Some(&attacker_origin),
        &attacker_host,
        &[],
    );
    assert_host_forbidden(&row4, &["card_hash", REBINDING_EVIDENCE]);

    // Row 5: dispatch without a hash must not reach 428.
    let row5 = server.request_with_host(
        "POST",
        "/api/sessions",
        Some(&spec),
        None,
        Some(&attacker_origin),
        &attacker_host,
        &[],
    );
    assert_host_forbidden(&row5, &["card_hash", REBINDING_EVIDENCE]);

    // Row 6: stop / directives / recovery-runs mutations.
    for suffix in ["stop", "directives", "recovery-runs"] {
        let response = server.request_with_host(
            "POST",
            &format!("/api/sessions/{session_id}/{suffix}"),
            Some(&serde_json::json!({})),
            None,
            Some(&attacker_origin),
            &attacker_host,
            &[],
        );
        assert_host_forbidden(&response, &[REBINDING_EVIDENCE]);
    }

    // Row 7: extension pack and profile mutations share the Host rule.
    for path in [
        "/api/extensions/packs",
        "/api/extensions/packs/example/1.0.0/verify",
        "/api/extensions/profiles/preview",
        "/api/extensions/profiles/register",
    ] {
        let response = server.request_with_host(
            "POST",
            path,
            Some(&serde_json::json!({})),
            None,
            Some(&attacker_origin),
            &attacker_host,
            &[],
        );
        assert_host_forbidden(&response, &[REBINDING_EVIDENCE]);
    }

    // Row 8: attacker Host without any Origin still refuses reads.
    let row8 = server.request_with_host("GET", "/api/runs", None, None, None, &attacker_host, &[]);
    assert_host_forbidden(&row8, &[REBINDING_RUN_ID, REBINDING_EVIDENCE]);

    // Row 9: attacker Host with a correct Origin is refused on the Host.
    let row9 = server.request_with_host(
        "POST",
        "/api/session-proposals",
        Some(&spec),
        None,
        Some(&loopback_origin),
        &attacker_host,
        &[],
    );
    assert_host_forbidden(&row9, &["card_hash"]);

    // Row 18: a forwarded host is not trusted.
    let row18 = server.request_with_host(
        "GET",
        "/api/runs",
        None,
        None,
        None,
        &attacker_host,
        &[("X-Forwarded-Host", loopback_host.as_str())],
    );
    assert_host_forbidden(&row18, &[REBINDING_RUN_ID, REBINDING_EVIDENCE]);

    // Rows 19-20: correct Host, disallowed Origin on a mutation.
    let row19 = server.request_with_host(
        "POST",
        "/api/session-proposals",
        Some(&spec),
        None,
        Some("http://127.0.0.1:1"),
        &loopback_host,
        &[],
    );
    assert_origin_forbidden(&row19, &["card_hash"]);
    for origin in [format!("https://127.0.0.1:{port}"), "null".to_string()] {
        let response = server.request_with_host(
            "POST",
            "/api/session-proposals",
            Some(&spec),
            None,
            Some(&origin),
            &loopback_host,
            &[],
        );
        assert_origin_forbidden(&response, &["card_hash"]);
    }

    // Row 21: a read with an attacker Origin but a legit Host is served, and
    // no CORS header is emitted (the browser cannot read the response).
    let row21 = server.request_with_host(
        "GET",
        "/api/runs",
        None,
        None,
        Some(&attacker_origin),
        &loopback_host,
        &[],
    );
    assert_eq!(row21.status, 200, "{}", row21.body);
    assert!(row21.header("access-control-allow-origin").is_none());

    // Rows 10-13, 22: sanctioned Host/Origin pairs keep passing, with no CORS.
    for (host, origin) in [
        (
            format!("127.0.0.1:{port}"),
            format!("http://127.0.0.1:{port}"),
        ),
        (
            format!("localhost:{port}"),
            format!("http://localhost:{port}"),
        ),
        (format!("[::1]:{port}"), format!("http://[::1]:{port}")),
        (
            format!("LOCALHOST:{port}"),
            format!("http://LOCALHOST:{port}"),
        ),
    ] {
        let read =
            server.request_with_host("GET", "/api/runs", None, None, Some(&origin), &host, &[]);
        assert_eq!(read.status, 200, "host {host}: {}", read.body);
        assert!(read.header("access-control-allow-origin").is_none());

        let mutation = server.request_with_host(
            "POST",
            "/api/sessions",
            Some(&spec),
            None,
            Some(&origin),
            &host,
            &[],
        );
        assert_eq!(
            mutation.status, 428,
            "host {host} must reach the route: {}",
            mutation.body
        );
        assert_eq!(mutation.json()["code"], "trial_confirmation_required");
        assert!(mutation.header("access-control-allow-origin").is_none());
    }

    server.stop();
}

/// Rows 26-28: token authentication on never overrides the Host refusal, and
/// a legitimate token request still passes.
#[cfg(unix)]
#[test]
fn rebinding_is_rejected_before_token_auth_for_reads_and_mutations() {
    let (repository, workspace) = rebinding_fixture();
    let mut server = start_rebinding_server(repository.path(), workspace.path(), true, "/", &[]);
    let port = server.port;
    let attacker_host = format!("{REBINDING_ATTACKER}:{port}");
    let attacker_origin = format!("http://{REBINDING_ATTACKER}:{port}");
    let loopback_host = format!("127.0.0.1:{port}");
    let loopback_origin = format!("http://127.0.0.1:{port}");
    let spec = session_spec();

    // Row 26: mutation without a token is refused on the Host, not with 401.
    let row26 = server.request_with_host(
        "POST",
        "/api/session-proposals",
        Some(&spec),
        None,
        Some(&attacker_origin),
        &attacker_host,
        &[],
    );
    assert_host_forbidden(&row26, &["card_hash"]);

    // Row 27: reads are refused on the Host even with token auth on.
    for path in [
        "/api/runs".to_string(),
        format!("/api/runs/{REBINDING_RUN_ID}/evidence?path=evidence/secret.txt"),
    ] {
        let response =
            server.request_with_host("GET", &path, None, None, None, &attacker_host, &[]);
        assert_host_forbidden(&response, &[REBINDING_RUN_ID, REBINDING_EVIDENCE]);
    }

    // Row 28: a legitimate token request is unaffected.
    let row28 = server.request_with_host(
        "POST",
        "/api/sessions",
        Some(&spec),
        Some(TEST_TRIAL_TOKEN),
        Some(&loopback_origin),
        &loopback_host,
        &[],
    );
    assert_eq!(row28.status, 428, "{}", row28.body);
    assert_eq!(row28.json()["code"], "trial_confirmation_required");

    server.stop();
}

/// Rows 23-25: the proxy allowlist authority is the only extra Host, and a
/// base path is covered by the same middleware.
#[cfg(unix)]
#[test]
fn proxy_allowlist_authority_and_base_path_follow_the_host_rule() {
    let (repository, workspace) = rebinding_fixture();
    let mut server = start_rebinding_server(
        repository.path(),
        workspace.path(),
        false,
        "/",
        &[("GUI_TRIAL_ALLOWED_ORIGINS", "https://gui.example.test")],
    );

    // Row 23: the allowlisted authority is accepted as Host and Origin.
    let allowed = server.request_with_host(
        "GET",
        "/api/runs",
        None,
        None,
        Some("https://gui.example.test"),
        "gui.example.test",
        &[],
    );
    assert_eq!(allowed.status, 200, "{}", allowed.body);
    let allowed_mutation = server.request_with_host(
        "POST",
        "/api/sessions",
        Some(&session_spec()),
        None,
        Some("https://gui.example.test"),
        "gui.example.test",
        &[],
    );
    assert_eq!(allowed_mutation.status, 428, "{}", allowed_mutation.body);

    // Row 24: any other proxied name is rejected.
    let other = server.request_with_host(
        "GET",
        "/api/runs",
        None,
        None,
        Some("https://other.example.test"),
        "other.example.test",
        &[],
    );
    assert_host_forbidden(&other, &[REBINDING_RUN_ID]);
    server.stop();

    // Row 25: the base path is covered by the same middleware.
    let mut base = start_rebinding_server(
        repository.path(),
        workspace.path(),
        false,
        "/proxy/commandagent",
        &[],
    );
    let base_port = base.port;
    let attacker_host = format!("{REBINDING_ATTACKER}:{base_port}");
    let refused = base.request_with_host(
        "GET",
        "/proxy/commandagent/api/runs",
        None,
        None,
        None,
        &attacker_host,
        &[],
    );
    assert_host_forbidden(&refused, &[REBINDING_RUN_ID]);
    let allowed = base.request_with_host(
        "GET",
        "/proxy/commandagent/api/runs",
        None,
        None,
        None,
        &format!("127.0.0.1:{base_port}"),
        &[],
    );
    assert_eq!(allowed.status, 200, "{}", allowed.body);
    base.stop();
}

/// Row 29: an invalid allowlist entry still fails closed at startup.
#[cfg(unix)]
#[test]
fn gui_server_rejects_invalid_allowed_origins_before_serving() {
    for value in ["http://x/path", "ftp://x", "http://x?y=1"] {
        let workspace = tempfile::tempdir().unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_gui_server"))
            .args(["--port", "0", "--base-path", "/"])
            .arg("--repository-root")
            .arg(env!("CARGO_MANIFEST_DIR"))
            .arg("--execution-root")
            .arg(workspace.path())
            .env("GUI_TRIAL_ALLOWED_ORIGINS", value)
            .output()
            .unwrap();
        assert!(!output.status.success(), "accepted {value}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("trial origin"),
            "stderr for {value}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

// Issue #554 A: without an execution root the allowlist must still be read, so
// an allowlisted proxy authority is a valid `Host`/`Origin` while every other
// authority, rebinding pair, and forwarded header stays refused, and the
// mutation routes keep reporting the disabled execution root.

#[cfg(unix)]
const DASHBOARD_ALLOWLIST: &str = "https://gw.example";
#[cfg(unix)]
const DASHBOARD_HOST: &str = "gw.example";

/// Start a dashboard-only server (no `--execution-root`) with the given extra
/// environment. `authenticated` toggles `--trial-token-auth on` with the test
/// token, mirroring `Server::start_with_repository_root_and_env`.
#[cfg(unix)]
fn dashboard_only_with_env(
    repository_root: &std::path::Path,
    authenticated: bool,
    environment: &[(&str, &str)],
) -> Server {
    let static_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("gui/out");
    Server::start_with_repository_root_and_env(
        None,
        std::path::Path::new(env!("CARGO_BIN_EXE_commandagent")),
        authenticated,
        repository_root,
        StaticExport::new(&static_root, "/").with_provider_hosts(ProviderHosts {
            ollama: "http://127.0.0.1:9",
            lm_studio: "http://127.0.0.1:9",
        }),
        None,
        environment,
    )
}

/// Rows 1-8: a dashboard-only server accepts the allowlisted authority as
/// `Host` (case-insensitively, for reads and the static index) while an
/// unlisted authority, a rebinding pair, and a forwarded header are refused,
/// and the mutation routes stay disabled.
#[cfg(unix)]
#[test]
fn execution_root_less_allowlist_host_and_origin_are_enforced() {
    let (repository, _workspace) = rebinding_fixture();
    let allowlist = [("GUI_TRIAL_ALLOWED_ORIGINS", DASHBOARD_ALLOWLIST)];
    let mut server = dashboard_only_with_env(repository.path(), false, &allowlist);
    let port = server.port;

    // Rows 1-3: the allowlisted Host passes on reads and the static index, and
    // the comparison is ASCII case-insensitive.
    for (method, path, host) in [
        ("GET", "/api/runs", DASHBOARD_HOST),
        ("GET", "/api/runtime-status", DASHBOARD_HOST),
        ("GET", "/", DASHBOARD_HOST),
        ("GET", "/api/runs", "GW.EXAMPLE"),
    ] {
        let response = server.request_with_host(method, path, None, None, None, host, &[]);
        assert_eq!(
            response.status, 200,
            "{path} host {host}: {}",
            response.body
        );
    }

    // Row 4: any authority outside the allowlist and the loopback set is
    // refused with the two-key coded body that never echoes the Host.
    for host in [
        format!("{REBINDING_ATTACKER}:{port}"),
        "evil.gw.example".to_string(),
        "gw.example:443".to_string(),
        "gw.example.".to_string(),
    ] {
        let response = server.request_with_host("GET", "/api/runs", None, None, None, &host, &[]);
        assert_host_forbidden(&response, &[host.as_str(), REBINDING_RUN_ID]);
    }

    // Row 5: a rebinding pair is refused on reads and mutations.
    let attacker_host = format!("{REBINDING_ATTACKER}:{port}");
    let attacker_origin = format!("http://{REBINDING_ATTACKER}:{port}");
    let read = server.request_with_host(
        "GET",
        "/api/runs",
        None,
        None,
        Some(&attacker_origin),
        &attacker_host,
        &[],
    );
    assert_host_forbidden(&read, &[REBINDING_RUN_ID, REBINDING_EVIDENCE]);
    let mutation = server.request_with_host(
        "POST",
        "/api/session-proposals",
        Some(&session_spec()),
        None,
        Some(&attacker_origin),
        &attacker_host,
        &[],
    );
    assert_host_forbidden(&mutation, &["card_hash"]);

    // Row 6: a forwarded host header is never trusted.
    let forwarded = server.request_with_host(
        "GET",
        "/api/runs",
        None,
        None,
        None,
        &attacker_host,
        &[("X-Forwarded-Host", DASHBOARD_HOST)],
    );
    assert_host_forbidden(&forwarded, &[REBINDING_RUN_ID]);

    // Row 7: with an allowlisted Host and Origin the mutation routes still
    // report the disabled execution root before any Origin or token check.
    for path in ["/api/session-proposals", "/api/sessions"] {
        let response = server.request_with_host(
            "POST",
            path,
            Some(&session_spec()),
            None,
            Some(DASHBOARD_ALLOWLIST),
            DASHBOARD_HOST,
            &[],
        );
        assert_eq!(response.status, 503, "{path}: {}", response.body);
        assert_error(
            &response,
            "trial_execution_disabled",
            "trial execution is disabled; configure --execution-root",
        );
    }

    server.stop();

    // Row 8: without an allowlist only loopback is accepted.
    let mut bare = dashboard_only_with_env(repository.path(), false, &[]);
    let refused = bare.request_with_host("GET", "/api/runs", None, None, None, DASHBOARD_HOST, &[]);
    assert_host_forbidden(&refused, &[REBINDING_RUN_ID]);
    bare.stop();
}

/// Rows 10 and 12: a dashboard-only server fails closed on an invalid allowlist
/// and on `--trial-token-auth on` with no token, without printing the token.
#[test]
fn execution_root_less_startup_fails_closed_on_invalid_configuration() {
    for value in ["https://gw.example/path", "ftp://x", "http://x?y=1"] {
        let output = Command::new(env!("CARGO_BIN_EXE_gui_server"))
            .args(["--port", "0", "--base-path", "/"])
            .arg("--repository-root")
            .arg(env!("CARGO_MANIFEST_DIR"))
            .env("GUI_TRIAL_ALLOWED_ORIGINS", value)
            .env_remove("GUI_TRIAL_TOKEN")
            .output()
            .unwrap();
        assert!(!output.status.success(), "accepted {value}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("trial origin"),
            "stderr for {value}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let output = Command::new(env!("CARGO_BIN_EXE_gui_server"))
        .args(["--port", "0", "--base-path", "/"])
        .arg("--repository-root")
        .arg(env!("CARGO_MANIFEST_DIR"))
        .args(["--trial-token-auth", "on"])
        .env_remove("GUI_TRIAL_TOKEN")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("GUI_TRIAL_TOKEN"), "{stderr}");
    assert!(stderr.contains("--trial-token-auth"), "{stderr}");
}

/// Rows 13 and 15: a dashboard-only server still enforces the profile
/// authentication and Origin rules, with an allowlisted Host.
#[cfg(unix)]
#[test]
fn execution_root_less_profile_mutations_enforce_token_and_origin() {
    let (repository, _workspace) = rebinding_fixture();
    let body = serde_json::json!({"path": "profiles/x.toml", "content": "id = \"x\""});
    let allowlist = [("GUI_TRIAL_ALLOWED_ORIGINS", DASHBOARD_ALLOWLIST)];

    // Row 13: token auth on requires the token even without an execution root.
    let mut authenticated = dashboard_only_with_env(repository.path(), true, &allowlist);
    let missing_token = authenticated.request_with_host(
        "POST",
        "/api/extensions/profiles/preview",
        Some(&body),
        None,
        Some(DASHBOARD_ALLOWLIST),
        DASHBOARD_HOST,
        &[],
    );
    assert_eq!(missing_token.status, 401, "{}", missing_token.body);
    assert_eq!(missing_token.json()["code"], "profile_auth_failed");
    authenticated.stop();

    // Row 15: an allowlisted Host with a disallowed Origin is refused.
    let mut server = dashboard_only_with_env(repository.path(), false, &allowlist);
    let bad_origin = server.request_with_host(
        "POST",
        "/api/extensions/profiles/preview",
        Some(&body),
        None,
        Some("https://attacker.example"),
        DASHBOARD_HOST,
        &[],
    );
    assert_eq!(bad_origin.status, 403, "{}", bad_origin.body);
    assert_eq!(bad_origin.json()["code"], "profile_origin_not_allowed");
    server.stop();
}

/// Wait, with a finite deadline, for the `gui_server` child to print its
/// listening line on stdout. A child that exits or closes stdout before the
/// line arrives fails immediately instead of hanging the harness.
#[cfg(unix)]
fn await_listen_line(
    clock: &impl gui_wait::Clock,
    child: &mut Child,
    stdout: &mut BufReader<std::process::ChildStdout>,
    timeout: Duration,
) -> String {
    use std::os::fd::AsRawFd;

    gui_wait::wait_for(clock, "the gui_server listening line", timeout, || {
        let mut poll_fd = libc::pollfd {
            fd: stdout.get_ref().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `poll_fd` is a live local for the call and nfds is 1; the fd belongs to
        // `stdout`, which this closure borrows, so it stays open; the 0 timeout never blocks.
        let ready = unsafe { libc::poll(&mut poll_fd, 1, 0) };
        if ready < 0 {
            return gui_wait::Poll::Failed(format!(
                "polling gui_server stdout failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        if ready > 0 {
            let mut line = String::new();
            return match stdout.read_line(&mut line) {
                Ok(0) => gui_wait::Poll::Failed(
                    "gui_server closed stdout before printing a listening line".to_string(),
                ),
                Ok(_) => gui_wait::Poll::Ready(line),
                Err(error) => {
                    gui_wait::Poll::Failed(format!("reading gui_server stdout failed: {error}"))
                }
            };
        }
        match child.try_wait() {
            Ok(Some(status)) => gui_wait::Poll::Failed(format!(
                "gui_server exited before printing a listening line: {status}"
            )),
            Ok(None) => gui_wait::Poll::Pending(
                "waiting for gui_server to print its listening line".to_string(),
            ),
            Err(error) => {
                gui_wait::Poll::Failed(format!("cannot poll the gui_server process: {error}"))
            }
        }
    })
}

#[cfg(unix)]
#[test]
fn server_ready_wait_returns_the_printed_line() {
    let mut child = Command::new("sh")
        .args([
            "-c",
            "printf 'gui_server listening on http://127.0.0.1:43210/\\n'",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let clock = gui_wait::SystemClock::new();
    let line = await_listen_line(&clock, &mut child, &mut stdout, Duration::from_secs(5));
    assert!(line.contains("127.0.0.1:43210"), "{line}");
    let _ = child.wait();
}

#[cfg(unix)]
#[test]
#[should_panic(expected = "before printing a listening line")]
fn server_ready_wait_fails_when_the_child_stops_before_ready() {
    let mut child = Command::new("sh")
        .args(["-c", "exit 7"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let clock = gui_wait::SystemClock::new();
    let _ = await_listen_line(&clock, &mut child, &mut stdout, Duration::from_secs(5));
}

#[cfg(unix)]
#[test]
#[should_panic(expected = "timed out")]
fn server_ready_wait_times_out_when_no_listening_line_arrives() {
    let mut child = Command::new("sh")
        .args(["-c", "sleep 1"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let clock = gui_wait::SystemClock::new();
    let _ = await_listen_line(&clock, &mut child, &mut stdout, Duration::from_millis(150));
}

#[cfg(unix)]
struct Server {
    child: Child,
    port: u16,
    _stdout: BufReader<std::process::ChildStdout>,
}

#[cfg(unix)]
#[derive(Clone, Copy)]
struct StaticExport<'a> {
    root: &'a std::path::Path,
    base_path: &'a str,
    provider_hosts: Option<ProviderHosts<'a>>,
    openai_compatible: Option<OpenAiCompatibleHosts<'a>>,
}

#[cfg(unix)]
#[derive(Clone, Copy)]
struct OpenAiCompatibleHosts<'a> {
    base_url: &'a str,
    api_key_env: Option<&'a str>,
    context_budget: Option<&'a str>,
}

#[cfg(unix)]
#[derive(Clone, Copy)]
struct ProviderHosts<'a> {
    ollama: &'a str,
    lm_studio: &'a str,
}

#[cfg(unix)]
impl<'a> StaticExport<'a> {
    fn new(root: &'a std::path::Path, base_path: &'a str) -> Self {
        Self {
            root,
            base_path,
            provider_hosts: None,
            openai_compatible: None,
        }
    }

    fn with_provider_hosts(mut self, provider_hosts: ProviderHosts<'a>) -> Self {
        self.provider_hosts = Some(provider_hosts);
        self
    }

    fn with_openai_compatible(mut self, hosts: OpenAiCompatibleHosts<'a>) -> Self {
        self.openai_compatible = Some(hosts);
        self
    }
}

#[cfg(unix)]
impl Server {
    fn start(workspace: &std::path::Path, cli: &std::path::Path) -> Self {
        let static_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("gui/out");
        Self::start_with_workspace(Some(workspace), cli, true, &static_root, "/")
    }

    fn start_without_trial_token(workspace: &std::path::Path, cli: &std::path::Path) -> Self {
        let static_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("gui/out");
        Self::start_with_workspace(Some(workspace), cli, false, &static_root, "/")
    }

    fn start_with_delegate_env(
        workspace: &std::path::Path,
        cli: &std::path::Path,
        environment: &[(&str, &str)],
    ) -> Self {
        let static_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("gui/out");
        Self::start_with_repository_root_and_env(
            Some(workspace),
            cli,
            true,
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
            StaticExport::new(&static_root, "/"),
            None,
            environment,
        )
    }

    fn start_with_delegate_env_and_runs_root(
        workspace: &std::path::Path,
        cli: &std::path::Path,
        environment: &[(&str, &str)],
        runs_root: &std::path::Path,
    ) -> Self {
        let static_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("gui/out");
        let extra_arguments = [std::ffi::OsStr::new("--runs-root"), runs_root.as_os_str()];
        Self::start_with_repository_root_and_env_and_sigint(
            Some(workspace),
            cli,
            true,
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
            StaticExport::new(&static_root, "/"),
            None,
            environment,
            false,
            &extra_arguments,
        )
    }

    fn start_with_extension(
        workspace: &std::path::Path,
        extension_root: &std::path::Path,
        authenticated: bool,
    ) -> Self {
        Self::start_with_extension_and_cli(
            workspace,
            extension_root,
            authenticated,
            std::path::Path::new(env!("CARGO_BIN_EXE_commandagent")),
        )
    }

    fn start_with_extension_and_cli(
        workspace: &std::path::Path,
        extension_root: &std::path::Path,
        authenticated: bool,
        cli: &std::path::Path,
    ) -> Self {
        let static_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("gui/out");
        Self::start_with_repository_root_and_env(
            Some(workspace),
            cli,
            authenticated,
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
            StaticExport::new(&static_root, "/"),
            Some(extension_root),
            &[],
        )
    }

    fn start_dashboard_only() -> Self {
        let static_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("gui/out");
        Self::start_dashboard_only_with_static_root(&static_root)
    }

    fn start_dashboard_only_with_provider_hosts(
        repository_root: &std::path::Path,
        provider_hosts: ProviderHosts<'_>,
        environment: &[(&str, &str)],
    ) -> Self {
        let static_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("gui/out");
        Self::start_with_repository_root_and_env(
            None,
            std::path::Path::new(env!("CARGO_BIN_EXE_commandagent")),
            false,
            repository_root,
            StaticExport::new(&static_root, "/").with_provider_hosts(provider_hosts),
            None,
            environment,
        )
    }

    fn start_dashboard_only_with_openai_compatible(
        repository_root: &std::path::Path,
        hosts: OpenAiCompatibleHosts<'_>,
        environment: &[(&str, &str)],
    ) -> Self {
        let static_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("gui/out");
        Self::start_with_repository_root_and_env(
            None,
            std::path::Path::new(env!("CARGO_BIN_EXE_commandagent")),
            false,
            repository_root,
            StaticExport::new(&static_root, "/").with_openai_compatible(hosts),
            None,
            environment,
        )
    }

    fn start_with_openai_compatible(
        workspace: &std::path::Path,
        cli: &std::path::Path,
        hosts: OpenAiCompatibleHosts<'_>,
        environment: &[(&str, &str)],
    ) -> Self {
        let static_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("gui/out");
        Self::start_with_repository_root_and_env(
            Some(workspace),
            cli,
            true,
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
            StaticExport::new(&static_root, "/").with_openai_compatible(hosts),
            None,
            environment,
        )
    }

    fn start_dashboard_only_with_static_root(static_root: &std::path::Path) -> Self {
        Self::start_dashboard_only_with_static_root_at_base_path(static_root, "/")
    }

    fn start_dashboard_only_with_static_root_at_base_path(
        static_root: &std::path::Path,
        base_path: &str,
    ) -> Self {
        Self::start_with_workspace(
            None,
            std::path::Path::new(env!("CARGO_BIN_EXE_commandagent")),
            false,
            static_root,
            base_path,
        )
    }

    fn start_dashboard_only_at_repository_root(repository_root: &std::path::Path) -> Self {
        let static_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("gui/out");
        Self::start_with_repository_root(
            None,
            std::path::Path::new(env!("CARGO_BIN_EXE_commandagent")),
            false,
            repository_root,
            &static_root,
            "/",
        )
    }

    fn start_dashboard_only_with_extension(extension_root: &std::path::Path) -> Self {
        let static_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("gui/out");
        Self::start_with_repository_root_and_env(
            None,
            std::path::Path::new(env!("CARGO_BIN_EXE_commandagent")),
            false,
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
            StaticExport::new(&static_root, "/"),
            Some(extension_root),
            &[],
        )
    }

    fn start_with_workspace(
        workspace: Option<&std::path::Path>,
        cli: &std::path::Path,
        authenticated: bool,
        static_root: &std::path::Path,
        base_path: &str,
    ) -> Self {
        Self::start_with_repository_root(
            workspace,
            cli,
            authenticated,
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
            static_root,
            base_path,
        )
    }

    fn start_with_repository_root(
        workspace: Option<&std::path::Path>,
        cli: &std::path::Path,
        authenticated: bool,
        repository_root: &std::path::Path,
        static_root: &std::path::Path,
        base_path: &str,
    ) -> Self {
        Self::start_with_repository_root_and_env(
            workspace,
            cli,
            authenticated,
            repository_root,
            StaticExport::new(static_root, base_path),
            None,
            &[],
        )
    }

    fn start_with_repository_root_and_env(
        workspace: Option<&std::path::Path>,
        cli: &std::path::Path,
        authenticated: bool,
        repository_root: &std::path::Path,
        static_export: StaticExport<'_>,
        extension_root: Option<&std::path::Path>,
        environment: &[(&str, &str)],
    ) -> Self {
        Self::start_with_repository_root_and_env_and_sigint(
            workspace,
            cli,
            authenticated,
            repository_root,
            static_export,
            extension_root,
            environment,
            false,
            &[],
        )
    }

    fn start_with_repository_root_and_roots(
        repository_root: &std::path::Path,
        runs_root: &std::path::Path,
        bench_root: &std::path::Path,
    ) -> Self {
        let static_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("gui/out");
        let extra_arguments = [
            std::ffi::OsStr::new("--runs-root"),
            runs_root.as_os_str(),
            std::ffi::OsStr::new("--bench-root"),
            bench_root.as_os_str(),
        ];
        Self::start_with_repository_root_and_env_and_sigint(
            None,
            std::path::Path::new(env!("CARGO_BIN_EXE_commandagent")),
            false,
            repository_root,
            StaticExport::new(&static_root, "/"),
            None,
            &[],
            false,
            &extra_arguments,
        )
    }

    fn start_with_workspace_and_roots(
        workspace: &std::path::Path,
        cli: &std::path::Path,
        repository_root: &std::path::Path,
        runs_root: &std::path::Path,
        bench_root: &std::path::Path,
    ) -> Self {
        let static_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("gui/out");
        let extra_arguments = [
            std::ffi::OsStr::new("--runs-root"),
            runs_root.as_os_str(),
            std::ffi::OsStr::new("--bench-root"),
            bench_root.as_os_str(),
        ];
        Self::start_with_repository_root_and_env_and_sigint(
            Some(workspace),
            cli,
            true,
            repository_root,
            StaticExport::new(&static_root, "/"),
            None,
            &[],
            false,
            &extra_arguments,
        )
    }

    /// Start `gui_server` with `SIGINT` ignored in that child process only, as
    /// a daemon, CI harness, or shell background job would. The ignored
    /// disposition must not reach the delegated CLI.
    fn start_with_ignored_sigint(workspace: &std::path::Path, cli: &std::path::Path) -> Self {
        let static_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("gui/out");
        Self::start_with_repository_root_and_env_and_sigint(
            Some(workspace),
            cli,
            true,
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
            StaticExport::new(&static_root, "/"),
            None,
            &[],
            true,
            &[],
        )
    }

    #[allow(clippy::too_many_arguments, reason = "test server wiring")]
    fn start_with_repository_root_and_env_and_sigint(
        workspace: Option<&std::path::Path>,
        cli: &std::path::Path,
        authenticated: bool,
        repository_root: &std::path::Path,
        static_export: StaticExport<'_>,
        extension_root: Option<&std::path::Path>,
        environment: &[(&str, &str)],
        ignore_sigint: bool,
        extra_arguments: &[&std::ffi::OsStr],
    ) -> Self {
        let StaticExport {
            root,
            base_path,
            provider_hosts,
            openai_compatible,
        } = static_export;
        let mut command = Command::new(env!("CARGO_BIN_EXE_gui_server"));
        command
            .args(["--port", "0", "--base-path", base_path])
            .arg("--repository-root")
            .arg(repository_root)
            .arg("--static-dir")
            .arg(root)
            .arg("--commandagent-bin")
            .arg(cli)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command.envs(environment.iter().copied());
        if let Some(provider_hosts) = provider_hosts {
            command
                .args(["--ollama-host", provider_hosts.ollama])
                .args(["--lm-studio-host", provider_hosts.lm_studio]);
        }
        if let Some(hosts) = openai_compatible {
            command.args(["--openai-compatible-base-url", hosts.base_url]);
            if let Some(api_key_env) = hosts.api_key_env {
                command.args(["--openai-compatible-api-key-env", api_key_env]);
            }
            if let Some(context_budget) = hosts.context_budget {
                command.args(["--openai-compatible-context-budget", context_budget]);
            }
        }
        if let Some(workspace) = workspace {
            command.arg("--execution-root").arg(workspace);
        }
        if let Some(extension_root) = extension_root {
            command.arg("--extension-root").arg(extension_root);
        }
        for argument in extra_arguments {
            command.arg(argument);
        }
        if authenticated {
            command
                .args(["--trial-token-auth", "on"])
                .env("GUI_TRIAL_TOKEN", TEST_TRIAL_TOKEN);
        } else {
            command.env_remove("GUI_TRIAL_TOKEN");
        }
        if ignore_sigint {
            use std::os::unix::process::CommandExt;
            // SAFETY: `pre_exec` runs between `fork` and `exec`; the closure
            // only calls `signal(2)`, which POSIX lists as async-signal-safe,
            // and changes only this child's disposition before it execs.
            unsafe {
                command.pre_exec(|| {
                    libc::signal(libc::SIGINT, libc::SIG_IGN);
                    Ok(())
                });
            }
        }
        let mut child = command.spawn().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let clock = gui_wait::SystemClock::new();
        let line = await_listen_line(
            &clock,
            &mut child,
            &mut stdout,
            gui_wait::SERVER_READY_TIMEOUT,
        );
        let port = line
            .split("127.0.0.1:")
            .nth(1)
            .and_then(|tail| tail.split('/').next())
            .and_then(|value| value.parse().ok())
            .unwrap_or_else(|| {
                let mut error = String::new();
                child
                    .stderr
                    .take()
                    .unwrap()
                    .read_to_string(&mut error)
                    .unwrap();
                panic!("unable to parse server address: {line}; stderr: {error}")
            });
        Self {
            child,
            port,
            _stdout: stdout,
        }
    }

    fn request(&self, method: &str, path: &str, body: Option<&serde_json::Value>) -> HttpResponse {
        let origin = format!("http://127.0.0.1:{}", self.port);
        self.request_with_access_and_headers(
            method,
            path,
            body,
            Some(TEST_TRIAL_TOKEN),
            Some(&origin),
            &[],
        )
    }

    fn request_if_none_match(&self, path: &str, etag: &str) -> HttpResponse {
        let origin = format!("http://127.0.0.1:{}", self.port);
        self.request_with_access_and_headers(
            "GET",
            path,
            None,
            Some(TEST_TRIAL_TOKEN),
            Some(&origin),
            &[("If-None-Match", etag)],
        )
    }

    fn request_without_access(
        &self,
        method: &str,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> HttpResponse {
        self.request_with_access(method, path, body, None, None)
    }

    fn request_with_access(
        &self,
        method: &str,
        path: &str,
        body: Option<&serde_json::Value>,
        token: Option<&str>,
        origin: Option<&str>,
    ) -> HttpResponse {
        self.request_with_access_and_headers(method, path, body, token, origin, &[])
    }

    fn request_with_access_and_headers(
        &self,
        method: &str,
        path: &str,
        body: Option<&serde_json::Value>,
        token: Option<&str>,
        origin: Option<&str>,
        extra_headers: &[(&str, &str)],
    ) -> HttpResponse {
        let host = format!("127.0.0.1:{}", self.port);
        self.request_with_host(method, path, body, token, origin, &host, extra_headers)
    }

    #[allow(clippy::too_many_arguments, reason = "raw HTTP wire parts")]
    fn request_with_host(
        &self,
        method: &str,
        path: &str,
        body: Option<&serde_json::Value>,
        token: Option<&str>,
        origin: Option<&str>,
        host: &str,
        extra_headers: &[(&str, &str)],
    ) -> HttpResponse {
        let body = body.map(ToString::to_string).unwrap_or_default();
        let authorization = token
            .map(|token| format!("Authorization: Bearer {token}\r\n"))
            .unwrap_or_default();
        let origin = origin
            .map(|origin| format!("Origin: {origin}\r\n"))
            .unwrap_or_default();
        let extra_headers = extra_headers
            .iter()
            .map(|(name, value)| format!("{name}: {value}\r\n"))
            .collect::<String>();
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nHost: {host}\r\n{authorization}{origin}{extra_headers}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let (head, body) = response.split_once("\r\n\r\n").unwrap();
        let status = head
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse::<u16>()
            .unwrap();
        let headers = head
            .lines()
            .skip(1)
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.to_ascii_lowercase(), value.trim().to_string()))
            .collect();
        HttpResponse {
            status,
            headers,
            body: body.to_string(),
        }
    }

    fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(unix)]
impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(unix)]
struct HttpResponse {
    status: u16,
    headers: BTreeMap<String, String>,
    body: String,
}

#[cfg(unix)]
impl HttpResponse {
    fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.body).unwrap()
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }
}

#[cfg(unix)]
fn spawn_json_server(
    expected_path: &'static str,
    body: &'static str,
    expected_authorization: Option<&'static str>,
) -> (String, std::thread::JoinHandle<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let host = format!("http://{}", listener.local_addr().unwrap());
    let worker = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0_u8; 4096];
        let read = stream.read(&mut request).unwrap();
        let request = String::from_utf8_lossy(&request[..read]);
        assert!(
            request.starts_with(&format!("GET {expected_path} HTTP/1.1")),
            "{request}"
        );
        if let Some(expected) = expected_authorization {
            assert!(
                request
                    .to_ascii_lowercase()
                    .contains(&format!("authorization: {}", expected.to_ascii_lowercase())),
                "{request}"
            );
        }
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    (host, worker)
}

#[cfg(unix)]
fn assert_error(response: &HttpResponse, code: &str, error: &str) {
    assert_eq!(
        response.json(),
        serde_json::json!({
            "code": code,
            "error": error,
        })
    );
}

#[cfg(unix)]
fn shell_lines(lines: &[&str]) -> String {
    lines
        .iter()
        .map(|line| format!("'{}'", line.replace('\'', "'\\''")))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(unix)]
fn recovery_scenario_script(events: &[&str], plan_lines: &[&str]) -> String {
    let mut script = String::from(
        "#!/bin/sh\nif [ \"${1-}\" = \"--version\" ]; then printf 'commandagent 0.1.0 test\\n'; exit 0; fi\nmkdir -p .commandagent/plans\n",
    );
    if !plan_lines.is_empty() {
        script.push_str(&format!(
            "printf '%s\\n' {} > .commandagent/plans/recovery.yaml\n",
            shell_lines(plan_lines)
        ));
    }
    script.push_str(&format!(
        "printf '%s\\n' {} > \"$COMMANDAGENT_EVAL_EVENTS\"\n",
        shell_lines(events)
    ));
    script
}

#[cfg(unix)]
#[test]
fn force_stopped_session_without_final_next_action_reports_null_not_none() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let cli = temp.path().join("no-final-next-action-cli");
    exec_fixture::stage(
        &cli,
        Some(
            r#"#!/bin/sh
printf '%s\n' '{"event":"ultra_final_acceptance","profile":"python-cli","effective_profile":"python-cli","next_action":"none"}' '{"event":"tui_command_stop","ok":true,"status":"completed","profile":"python-cli","effective_profile":"python-cli","assurance_level":"reduced"}' > "$COMMANDAGENT_EVAL_EVENTS"
"#,
        ),
        "755",
    );
    let mut server = Server::start(&workspace, &cli);
    let spec = session_spec();
    let proposal = server.request("POST", "/api/session-proposals", Some(&spec));
    assert_eq!(proposal.status, 200, "{}", proposal.body);
    let mut confirmed = spec;
    confirmed["confirmation_hash"] = proposal.json()["card_hash"].clone();
    let created = server.request("POST", "/api/sessions", Some(&confirmed));
    assert_eq!(created.status, 202, "{}", created.body);
    let id = created.json()["id"].as_str().unwrap().to_string();
    let events_path = runs_dir(&workspace).join(&id).join("events.jsonl");
    wait_for_event(&events_path, "tui_command_stop", SESSION_STATE_TIMEOUT);
    wait_for_idle_lease(&server, gui_wait::IDLE_LEASE_TIMEOUT);
    let status = server.request("GET", &format!("/api/sessions/{id}"), None);
    assert_eq!(status.status, 200, "{}", status.body);
    let status_json = status.json();
    assert!(
        status_json.as_object().unwrap().contains_key("next_action"),
        "{}",
        status.body
    );
    assert!(status_json["next_action"].is_null(), "{}", status.body);
    server.stop();
}

#[cfg(unix)]
fn launch_fixture_session(server: &Server) -> serde_json::Value {
    let spec = session_spec();
    let proposal = server.request("POST", "/api/session-proposals", Some(&spec));
    assert_eq!(proposal.status, 200, "{}", proposal.body);
    let mut confirmed = spec;
    confirmed["confirmation_hash"] = proposal.json()["card_hash"].clone();
    let created = server.request("POST", "/api/sessions", Some(&confirmed));
    assert_eq!(created.status, 202, "{}", created.body);
    let created = created.json();
    assert!(created["process_generation"].as_str().is_some());
    created
}

#[cfg(unix)]
fn wait_for_path(path: &std::path::Path, timeout: Duration) {
    let clock = gui_wait::SystemClock::new();
    gui_wait::wait_for(
        &clock,
        &format!("{} to appear", path.display()),
        timeout,
        || {
            if path.is_file() {
                gui_wait::Poll::Ready(())
            } else {
                gui_wait::Poll::Pending(format!("{} is not a file yet", path.display()))
            }
        },
    );
}

#[cfg(unix)]
fn wait_for_event(path: &std::path::Path, event: &str, timeout: Duration) -> String {
    let clock = gui_wait::SystemClock::new();
    gui_wait::wait_for(
        &clock,
        &format!("the {event} event in {}", path.display()),
        timeout,
        || match std::fs::read_to_string(path) {
            Ok(events) if events.contains(&format!("\"event\":\"{event}\"")) => {
                gui_wait::Poll::Ready(events)
            }
            Ok(_) => gui_wait::Poll::Pending(format!("{} has no {event} yet", path.display())),
            Err(error) => {
                gui_wait::Poll::Pending(format!("{} is not readable yet: {error}", path.display()))
            }
        },
    )
}

#[cfg(unix)]
fn wait_for_idle_lease(server: &Server, timeout: Duration) {
    let clock = gui_wait::SystemClock::new();
    gui_wait::wait_for(
        &clock,
        "the trial workspace lease to return to idle",
        timeout,
        || {
            let lease = server.request("GET", "/api/trial-workspace", None);
            if lease.status != 200 {
                return gui_wait::Poll::Failed(format!(
                    "the trial workspace probe failed with status {}",
                    lease.status
                ));
            }
            let status = lease.json()["status"].clone();
            if status == "idle" {
                gui_wait::Poll::Ready(())
            } else {
                gui_wait::Poll::Pending(format!("the trial workspace lease is {status}"))
            }
        },
    );
}

#[cfg(unix)]
fn wait_for_recovery_lease(server: &Server, timeout: Duration) {
    let clock = gui_wait::SystemClock::new();
    gui_wait::wait_for(
        &clock,
        "the trial workspace lease to require recovery",
        timeout,
        || {
            let lease = server.request("GET", "/api/trial-workspace", None);
            if lease.status != 200 {
                return gui_wait::Poll::Failed(format!(
                    "the trial workspace probe failed with status {}",
                    lease.status
                ));
            }
            let status = lease.json()["status"].clone();
            if status == "recovery_required" {
                gui_wait::Poll::Ready(())
            } else {
                gui_wait::Poll::Pending(format!("the trial workspace lease is {status}"))
            }
        },
    );
}

/// Wait until `GET /api/sessions/{id}` reports `expected` as the gate. The
/// gate is only `gate_3` once the server has observed the delegated process
/// generation end, so a single read right after the events can still see
/// `gate_2`.
#[cfg(unix)]
fn wait_for_session_gate(server: &Server, id: &str, expected: &str, timeout: Duration) {
    let clock = gui_wait::SystemClock::new();
    gui_wait::wait_for(
        &clock,
        &format!("session {id} to reach {expected}"),
        timeout,
        || {
            let status = server.request("GET", &format!("/api/sessions/{id}"), None);
            if status.status != 200 {
                return gui_wait::Poll::Failed(format!(
                    "the session probe failed with status {}",
                    status.status
                ));
            }
            let gate = status.json()["gate"].clone();
            if gate == expected {
                gui_wait::Poll::Ready(())
            } else if gate == "gate_2" {
                gui_wait::Poll::Pending(format!("session {id} is still at {gate}"))
            } else {
                gui_wait::Poll::Failed(format!("session {id} reached an unexpected gate {gate}"))
            }
        },
    );
}

#[cfg(unix)]
fn copy_recovered_artifacts(source: &std::path::Path, destination: &std::path::Path) {
    std::fs::create_dir_all(destination).unwrap();
    for entry in std::fs::read_dir(source).unwrap().flatten() {
        let name = entry.file_name();
        if name == ".commandagent" || name == ".anvil" {
            continue;
        }
        let from = entry.path();
        let to = destination.join(name);
        if from.is_dir() {
            copy_recovered_artifacts(&from, &to);
        } else {
            exec_fixture::copy(&from, &to);
        }
    }
}

#[cfg(unix)]
fn tree_bytes(root: &std::path::Path) -> BTreeMap<std::path::PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(root) else {
        return files;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            files.extend(tree_bytes(&path));
        } else if path.is_file() {
            let bytes = std::fs::read(&path).unwrap();
            files.insert(path, bytes);
        }
    }
    files
}

#[cfg(unix)]
fn parse_json_lines(text: &str) -> Vec<serde_json::Value> {
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[cfg(unix)]
fn signal_test_process(target: i32, signal: i32) -> i32 {
    // SAFETY: callers only signal a process or process group created by this test suite.
    unsafe { libc::kill(target, signal) }
}

#[cfg(unix)]
fn assert_process_group_absent(process_group: i32) {
    // Signal 0 only probes whether the group exists; it delivers no signal.
    assert_eq!(signal_test_process(-process_group, 0), -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
}

#[cfg(unix)]
fn kill_recorded_grandchild(pid_file: &std::path::Path, marker: &str) {
    let pid: i32 = std::fs::read_to_string(pid_file)
        .expect("the fixture must record its grandchild PID")
        .trim()
        .parse()
        .expect("the grandchild PID must be numeric");
    assert!(
        pid > 1 && pid != std::process::id() as i32,
        "refusing to signal unrelated PID {pid}"
    );
    let inspection = Command::new("ps")
        .args(["-o", "command=", "-p", &pid.to_string()])
        .output()
        .expect("inspect the recorded grandchild");
    let command = String::from_utf8_lossy(&inspection.stdout);
    assert!(
        inspection.status.success() && command.contains(marker),
        "refusing to signal PID {pid}; it is not this test's grandchild: {command}"
    );
    assert_eq!(signal_test_process(pid, libc::SIGKILL), 0);
}

fn session_spec() -> serde_json::Value {
    serde_json::json!({
        "goal": "Create a CLI --pattern filter command",
        "profile": "python-cli",
        "provider": "ollama",
        "model": "fixture-executor",
        "planner_provider": "ollama",
        "planner_model": "fixture-planner"
    })
}

#[cfg(unix)]
fn write_terminal_cli(path: &std::path::Path) {
    exec_fixture::stage(
        path,
        Some(
            "#!/bin/sh\nprintf '%s\\n' '{\"event\":\"tui_command_stop\",\"ok\":false,\"status\":\"failed\",\"assurance_level\":\"none\"}' > \"$COMMANDAGENT_EVAL_EVENTS\"\n",
        ),
        "755",
    );
}

#[cfg(unix)]
fn write_failure_projection_cli(path: &std::path::Path) {
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/corpus/apps/issue377-gui-failure-explanations/fixtures/failure.jsonl");
    exec_fixture::stage(
        path,
        Some(&format!(
            "#!/bin/sh\nmkdir -p .anvil/repairs .anvil/plans\nprintf '%s\\n' 'Repair the typed build failure.' > .anvil/repairs/repair-build.md\nprintf '%s\\n' 'name: Recovery Plan' > .anvil/plans/recovery-build.yaml\ncp '{}' \"$COMMANDAGENT_EVAL_EVENTS\"\n",
            fixture.display()
        )),
        "755",
    );
}

#[cfg(unix)]
fn write_pack_capture_cli(path: &std::path::Path) {
    exec_fixture::stage(
        path,
        Some(
            "#!/bin/sh\nif [ \"${1-}\" = \"--version\" ]; then printf 'commandagent 0.1.0 test\\n'; exit 0; fi\nenv | sort > \"${COMMANDAGENT_EVAL_EVENTS%/*}/delegated-env.txt\"\nprintf '%s\\n' '{\"event\":\"tui_command_stop\",\"ok\":false,\"status\":\"failed\",\"assurance_level\":\"none\"}' > \"$COMMANDAGENT_EVAL_EVENTS\"\n",
        ),
        "755",
    );
}

#[cfg(unix)]
fn write_recovery_run_cli(path: &std::path::Path) {
    exec_fixture::stage(
        path,
        Some(
            r#"#!/bin/sh
if [ "${1-}" = "--version" ]; then printf 'commandagent 0.1.0 test\n'; exit 0; fi
case " $* " in
  *" --run-ultra-plan "*)
    printf '%s\n' "$@" > "${COMMANDAGENT_EVAL_EVENTS%/*}/recovery-args.txt"
    previous=''
    plan=''
    for argument in "$@"; do
      if [ "$previous" = '--run-ultra-plan' ]; then plan="$argument"; break; fi
      previous="$argument"
    done
    cp "$plan" "${COMMANDAGENT_EVAL_EVENTS%/*}/executed-plan.yaml"
    : > "${COMMANDAGENT_EVAL_EVENTS%/*}/recovery-started"
    printf '%s\n' '{"event":"tui_command_start","command":"/run-ultra-plan"}' >> "$COMMANDAGENT_EVAL_EVENTS"
    trap 'printf "%s\n" "{\"event\":\"tui_command_stop\",\"ok\":false,\"status\":\"interrupted\",\"assurance_level\":\"none\",\"stop_reason\":\"interrupted by user\"}" >> "$COMMANDAGENT_EVAL_EVENTS"; exit 130' INT
    while :; do sleep 1; done
    ;;
  *)
    mkdir -p .commandagent/plans
    printf '%s\n' 'goal: "recover"' 'profile: "python-cli"' 'style: "recovery"' 'intent: "recover"' 'phases:' '  - id: "repair"' '    prompt: "repair"' '  - id: "verify"' '    prompt: "verify"' > .commandagent/plans/recovery.yaml
    printf '%s\n' '{"event":"recovery_prompt_saved","effective_profile":"python-cli","recovery_ultra_plan_path":".commandagent/plans/recovery.yaml","recovery_yaml_exists":true,"recovery_yaml_parse_ok":true,"recovery_command_targets_valid":true}' '{"event":"tui_command_stop","ok":false,"status":"failed","effective_profile":"python-cli","assurance_level":"none","recovery_ultra_plan_path":".commandagent/plans/recovery.yaml"}' > "$COMMANDAGENT_EVAL_EVENTS"
    ;;
esac
"#,
        ),
        "755",
    );
}

// Issue #506 — symlink and race coverage for the fd-relative no-follow reads.
// Every fixture uses synthetic values inside a tempdir; the "outside" directory
// is a sibling of the served root, never a real host path. The marker
// `H01_506_FAKE_outside_*` must never appear in a response body.
#[cfg(unix)]
const SECURITY_CANARY_506: &str = "H01_506_FAKE_outside_secret";

#[cfg(unix)]
fn write_static_root(root: &std::path::Path) {
    std::fs::create_dir_all(root).unwrap();
    std::fs::write(root.join("index.html"), "<!doctype html><title>GUI</title>").unwrap();
    std::fs::write(
        root.join("404.html"),
        "<!doctype html><title>Not found</title>",
    )
    .unwrap();
}

#[cfg(unix)]
#[test]
fn static_serving_refuses_symlinks_below_the_root() {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().unwrap();
    let static_root = temp.path().join("out");
    write_static_root(&static_root);
    let outside = temp.path().join("outside");
    std::fs::create_dir_all(outside.join("dir")).unwrap();
    std::fs::write(outside.join("secret.txt"), SECURITY_CANARY_506).unwrap();
    std::fs::write(
        outside.join("dir/page.js"),
        format!("{SECURITY_CANARY_506}\n"),
    )
    .unwrap();

    symlink(outside.join("secret.txt"), static_root.join("leak.txt")).unwrap();
    symlink(outside.join("dir"), static_root.join("assets")).unwrap();
    symlink(
        static_root.join("index.html"),
        static_root.join("alias.html"),
    )
    .unwrap();

    let mut server = Server::start_dashboard_only_with_static_root(&static_root);

    for path in ["/leak.txt", "/assets/page.js", "/alias.html"] {
        let response = server.request_without_access("GET", path, None);
        assert_eq!(response.status, 404, "{path}: {}", response.body);
        assert!(
            !response.body.contains(SECURITY_CANARY_506),
            "{path} leaked the outside canary: {}",
            response.body
        );
    }

    let index = server.request_without_access("GET", "/", None);
    assert_eq!(index.status, 200, "{}", index.body);
    assert!(index.body.contains("<title>GUI</title>"));
    server.stop();
}

#[cfg(unix)]
#[test]
fn static_serving_follows_a_symlinked_root() {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().unwrap();
    let real = temp.path().join("real-out");
    std::fs::create_dir_all(&real).unwrap();
    std::fs::write(
        real.join("index.html"),
        "<!doctype html><title>Root alias</title>",
    )
    .unwrap();
    let alias = temp.path().join("out-alias");
    symlink(&real, &alias).unwrap();

    let mut server = Server::start_dashboard_only_with_static_root(&alias);
    let index = server.request_without_access("GET", "/", None);
    assert_eq!(index.status, 200, "{}", index.body);
    assert!(index.body.contains("<title>Root alias</title>"));
    server.stop();
}

#[cfg(unix)]
#[test]
fn static_serving_returns_a_bodyless_404_without_the_page() {
    let temp = tempfile::tempdir().unwrap();
    let static_root = temp.path().join("out");
    std::fs::create_dir_all(&static_root).unwrap();
    std::fs::write(static_root.join("index.html"), "GUI").unwrap();

    let mut server = Server::start_dashboard_only_with_static_root(&static_root);
    let missing = server.request_without_access("GET", "/missing", None);
    assert_eq!(missing.status, 404, "{}", missing.body);
    assert!(missing.body.is_empty(), "{}", missing.body);
    server.stop();
}

#[cfg(unix)]
#[test]
fn static_serving_rejects_url_traversal() {
    let temp = tempfile::tempdir().unwrap();
    let static_root = temp.path().join("out");
    write_static_root(&static_root);
    std::fs::write(temp.path().join("outside.txt"), "outside-body").unwrap();

    let mut server = Server::start_dashboard_only_with_static_root(&static_root);
    for path in [
        "/../outside.txt",
        "/%2e%2e/outside.txt",
        "/..%2foutside.txt",
    ] {
        let response = server.request_without_access("GET", path, None);
        assert_eq!(response.status, 404, "{path}: {}", response.body);
        assert!(
            !response.body.contains("outside-body"),
            "{path}: {}",
            response.body
        );
    }
    server.stop();
}

#[cfg(unix)]
#[test]
fn static_serving_never_leaks_during_a_parent_swap() {
    use std::os::unix::fs::symlink;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let temp = tempfile::tempdir().unwrap();
    let static_root = temp.path().join("out");
    write_static_root(&static_root);
    let real = static_root.join("d");
    std::fs::create_dir_all(&real).unwrap();
    std::fs::write(real.join("f.txt"), "inside-body").unwrap();
    let outside = temp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("f.txt"), SECURITY_CANARY_506).unwrap();

    let mut server = Server::start_dashboard_only_with_static_root(&static_root);
    let stop = Arc::new(AtomicBool::new(false));
    let worker = {
        let stop = Arc::clone(&stop);
        let real = real.clone();
        let outside = outside.clone();
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let is_symlink = real
                    .symlink_metadata()
                    .map(|metadata| metadata.file_type().is_symlink())
                    .unwrap_or(false);
                if is_symlink {
                    let _ = std::fs::remove_file(&real);
                    let _ = std::fs::create_dir_all(&real);
                    let _ = std::fs::write(real.join("f.txt"), "inside-body");
                } else {
                    let _ = std::fs::remove_dir_all(&real);
                    let _ = symlink(&outside, &real);
                }
            }
        })
    };
    for _ in 0..200 {
        let response = server.request_without_access("GET", "/d/f.txt", None);
        assert!(
            !response.body.contains(SECURITY_CANARY_506),
            "leaked the outside canary: {}",
            response.body
        );
    }
    stop.store(true, Ordering::Relaxed);
    worker.join().unwrap();
    server.stop();
}

#[cfg(unix)]
#[test]
fn management_documents_refuse_symlinks_and_non_files_below_the_run() {
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::symlink;

    const RUN_ID: &str = "run-506";
    let repository = tempfile::tempdir().unwrap();
    let run_root = repository
        .path()
        .join("workspace/management/runs")
        .join(RUN_ID);
    std::fs::create_dir_all(run_root.join("evidence")).unwrap();
    std::fs::write(run_root.join("evidence/doc.md"), "inside evidence\n").unwrap();
    let outside = repository.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("doc.md"), format!("{SECURITY_CANARY_506}\n")).unwrap();

    symlink(outside.join("doc.md"), run_root.join("linkout.md")).unwrap();
    symlink(run_root.join("evidence/doc.md"), run_root.join("linkin.md")).unwrap();
    std::fs::create_dir(run_root.join("dir.md")).unwrap();
    let fifo = run_root.join("fifo.md");
    let name = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
    // SAFETY: `name` is a NUL-terminated CString that outlives the call; mkfifo only creates a
    // fifo inside this test's tempdir and keeps no pointer to it.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);

    let mut server = Server::start_dashboard_only_at_repository_root(repository.path());

    let inside = server.request_without_access(
        "GET",
        &format!("/api/runs/{RUN_ID}/evidence?path=evidence%2Fdoc.md"),
        None,
    );
    assert_eq!(inside.status, 200, "{}", inside.body);
    assert!(
        inside.json()["content"]
            .as_str()
            .unwrap()
            .contains("inside evidence")
    );

    for path in ["linkout.md", "linkin.md", "dir.md", "fifo.md"] {
        let response = server.request_without_access(
            "GET",
            &format!("/api/runs/{RUN_ID}/evidence?path={path}"),
            None,
        );
        assert_eq!(response.status, 404, "{path}: {}", response.body);
        assert!(
            !response.body.contains(SECURITY_CANARY_506),
            "{path} leaked the outside canary: {}",
            response.body
        );
    }
    server.stop();
}

#[cfg(unix)]
#[test]
fn run_evidence_never_leaks_during_a_parent_swap() {
    use std::os::unix::fs::symlink;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    const RUN_ID: &str = "run-506";
    let repository = tempfile::tempdir().unwrap();
    let run_root = repository
        .path()
        .join("workspace/management/runs")
        .join(RUN_ID);
    let real = run_root.join("evidence");
    std::fs::create_dir_all(&real).unwrap();
    std::fs::write(real.join("doc.md"), "inside-evidence-body").unwrap();
    let outside = repository.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("doc.md"), format!("{SECURITY_CANARY_506}\n")).unwrap();

    let mut server = Server::start_dashboard_only_at_repository_root(repository.path());
    let stop = Arc::new(AtomicBool::new(false));
    let worker = {
        let stop = Arc::clone(&stop);
        let real = real.clone();
        let outside = outside.clone();
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let is_symlink = real
                    .symlink_metadata()
                    .map(|metadata| metadata.file_type().is_symlink())
                    .unwrap_or(false);
                if is_symlink {
                    let _ = std::fs::remove_file(&real);
                    let _ = std::fs::create_dir_all(&real);
                    let _ = std::fs::write(real.join("doc.md"), "inside-evidence-body");
                } else {
                    let _ = std::fs::remove_dir_all(&real);
                    let _ = symlink(&outside, &real);
                }
            }
        })
    };
    let endpoint = format!("/api/runs/{RUN_ID}/evidence?path=evidence%2Fdoc.md");
    for _ in 0..200 {
        let response = server.request_without_access("GET", &endpoint, None);
        assert!(
            !response.body.contains(SECURITY_CANARY_506),
            "leaked the outside canary: {}",
            response.body
        );
    }
    stop.store(true, Ordering::Relaxed);
    worker.join().unwrap();
    server.stop();
}

#[cfg(unix)]
#[test]
fn session_documents_refuse_symlinked_artifacts_and_events() {
    use std::os::unix::fs::symlink;

    const SESSION_ID: &str = "018f0e32-7b80-7000-8000-000000000090";
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let run_root = workspace.join(".anvil/runs").join(SESSION_ID);
    std::fs::create_dir_all(&run_root).unwrap();
    std::fs::write(run_root.join("summary.md"), "inside summary\n").unwrap();
    let outside = temp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("doc.md"), format!("{SECURITY_CANARY_506}\n")).unwrap();
    std::fs::write(
        outside.join("events.jsonl"),
        format!("{{\"event\":\"{SECURITY_CANARY_506}\"}}\n"),
    )
    .unwrap();
    symlink(outside.join("doc.md"), run_root.join("link.md")).unwrap();
    symlink(outside.join("events.jsonl"), run_root.join("events.jsonl")).unwrap();

    let mut server = Server::start(
        &workspace,
        std::path::Path::new(env!("CARGO_BIN_EXE_commandagent")),
    );

    let artifacts = server.request(
        "GET",
        &format!("/api/sessions/{SESSION_ID}/artifacts?path=link.md"),
        None,
    );
    assert_eq!(artifacts.status, 404, "{}", artifacts.body);
    assert!(
        !artifacts.body.contains(SECURITY_CANARY_506),
        "{}",
        artifacts.body
    );

    let events = server.request(
        "GET",
        &format!("/api/sessions/{SESSION_ID}/events?tail=5"),
        None,
    );
    assert_eq!(events.status, 404, "{}", events.body);
    assert!(
        !events.body.contains(SECURITY_CANARY_506),
        "{}",
        events.body
    );

    let inside = server.request(
        "GET",
        &format!("/api/sessions/{SESSION_ID}/artifacts?path=summary.md"),
        None,
    );
    assert_eq!(inside.status, 200, "{}", inside.body);
    server.stop();
}

#[cfg(unix)]
#[test]
fn session_events_never_leak_during_a_leaf_swap() {
    use std::os::unix::fs::symlink;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    const SESSION_ID: &str = "018f0e32-7b80-7000-8000-000000000091";
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let run_root = workspace.join(".anvil/runs").join(SESSION_ID);
    std::fs::create_dir_all(&run_root).unwrap();
    let real = run_root.join("events.jsonl");
    std::fs::write(&real, "{\"event\":\"inside\"}\n").unwrap();
    let outside = temp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(
        outside.join("events.jsonl"),
        format!("{{\"event\":\"{SECURITY_CANARY_506}\"}}\n"),
    )
    .unwrap();

    let mut server = Server::start(
        &workspace,
        std::path::Path::new(env!("CARGO_BIN_EXE_commandagent")),
    );
    let stop = Arc::new(AtomicBool::new(false));
    let worker = {
        let stop = Arc::clone(&stop);
        let real = real.clone();
        let outside = outside.clone();
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let is_symlink = real
                    .symlink_metadata()
                    .map(|metadata| metadata.file_type().is_symlink())
                    .unwrap_or(false);
                if is_symlink {
                    let _ = std::fs::remove_file(&real);
                    let _ = std::fs::write(&real, "{\"event\":\"inside\"}\n");
                } else {
                    let _ = std::fs::remove_file(&real);
                    let _ = symlink(outside.join("events.jsonl"), &real);
                }
            }
        })
    };
    let endpoint = format!("/api/sessions/{SESSION_ID}/events?tail=1");
    for _ in 0..200 {
        let response = server.request("GET", &endpoint, None);
        assert!(
            !response.body.contains(SECURITY_CANARY_506),
            "leaked the outside canary: {}",
            response.body
        );
    }
    stop.store(true, Ordering::Relaxed);
    worker.join().unwrap();
    server.stop();
}

// Issue #562 — a run id that is a symlink (inward or outward) must not let a
// read escape the runs root, and an error body must never carry the server's
// absolute path. Every fixture uses synthetic values inside a tempdir; the
// "outside" directory is a sibling of the served repository, never a real host
// path. The marker `H01_562_FAKE_outside_*` must never appear in a body.
#[cfg(unix)]
const SECURITY_CANARY_562: &str = "H01_562_FAKE_outside_secret";

#[cfg(unix)]
struct RunSymlinkFixture {
    repository: tempfile::TempDir,
}

#[cfg(unix)]
fn run_symlink_fixture() -> RunSymlinkFixture {
    use std::os::unix::fs::symlink;

    let repository = tempfile::tempdir().unwrap();
    let runs_root = repository.path().join("workspace/management/runs");
    let run1 = runs_root.join("run1");
    std::fs::create_dir_all(run1.join("evidence")).unwrap();
    std::fs::write(run1.join("evidence/doc.md"), "inside-evidence\n").unwrap();
    std::fs::write(
        run1.join("acceptance-sheet.md"),
        "# Acceptance\n\nStatus: FULL 1/1\n",
    )
    .unwrap();
    std::fs::write(run1.join("measurement-report.md"), "# report\n").unwrap();
    std::fs::write(run1.join("big.md"), vec![b'x'; 1_048_577]).unwrap();

    let outside = repository.path().join("outside");
    let run_ext = outside.join("run-ext");
    std::fs::create_dir_all(run_ext.join("evidence")).unwrap();
    for relative in [
        "doc.md",
        "evidence/doc.md",
        "report.md",
        "acceptance-sheet.md",
        "measurement-report.md",
    ] {
        std::fs::write(run_ext.join(relative), format!("{SECURITY_CANARY_562}\n")).unwrap();
    }
    std::fs::write(
        outside.join("secret.md"),
        format!("{SECURITY_CANARY_562}\n"),
    )
    .unwrap();

    symlink(&run_ext, runs_root.join("linkrun")).unwrap();
    symlink(&run1, runs_root.join("linkrun-in")).unwrap();
    symlink(outside.join("secret.md"), run1.join("linkout.md")).unwrap();
    symlink(run1.join("evidence/doc.md"), run1.join("linkin.md")).unwrap();

    RunSymlinkFixture { repository }
}

#[cfg(unix)]
fn assert_response_has_no_leak_562(
    response: &HttpResponse,
    fixture: &RunSymlinkFixture,
    status: u16,
    code: &str,
) {
    assert_eq!(response.status, status, "{}", response.body);
    assert!(
        !response.body.contains(SECURITY_CANARY_562),
        "body leaked the outside canary: {}",
        response.body
    );
    for needle in [
        fixture.repository.path().to_string_lossy().to_string(),
        fixture
            .repository
            .path()
            .parent()
            .unwrap()
            .to_string_lossy()
            .to_string(),
    ] {
        assert!(
            !response.body.contains(&needle),
            "body leaked the absolute path {needle}: {}",
            response.body
        );
    }
    assert_eq!(response.json()["code"], code, "{}", response.body);
}

/// Rows 1, 2, 5, 6, 9: a symlinked run id is a 404 for both the evidence and the
/// detail endpoints, inward and outward, while the real run keeps its shape.
#[cfg(unix)]
#[test]
fn run_documents_refuse_a_symlinked_run_id() {
    let fixture = run_symlink_fixture();
    let mut server = Server::start_dashboard_only_at_repository_root(fixture.repository.path());

    // Row 1: an outward run-id symlink is refused for every evidence path.
    for path in ["doc.md", "evidence/doc.md", "report.md"] {
        let response = server.request_without_access(
            "GET",
            &format!("/api/runs/linkrun/evidence?path={path}"),
            None,
        );
        assert_response_has_no_leak_562(&response, &fixture, 404, "resource_not_found");
    }

    // Row 2: an inward run-id symlink is refused too (the #506 rule).
    let inward = server.request_without_access(
        "GET",
        "/api/runs/linkrun-in/evidence?path=evidence/doc.md",
        None,
    );
    assert_response_has_no_leak_562(&inward, &fixture, 404, "resource_not_found");

    // Rows 5 (D) and 6 (K): run_detail refuses both symlinked run ids.
    for id in ["linkrun", "linkrun-in"] {
        let response = server.request_without_access("GET", &format!("/api/runs/{id}"), None);
        assert_response_has_no_leak_562(&response, &fixture, 404, "resource_not_found");
    }

    // Row 9 (K): the normal evidence response keeps its identifiers and body.
    let normal =
        server.request_without_access("GET", "/api/runs/run1/evidence?path=evidence/doc.md", None);
    assert_eq!(normal.status, 200, "{}", normal.body);
    let body = normal.json();
    assert_eq!(body["id"], "doc.md");
    assert_eq!(body["path"], "evidence/doc.md");
    assert_eq!(body["content"], "inside-evidence\n");

    // The real detail also keeps its acceptance body.
    let detail = server.request_without_access("GET", "/api/runs/run1", None);
    assert_eq!(detail.status, 200, "{}", detail.body);
    assert_eq!(detail.json()["id"], "run1");
    assert!(
        detail.json()["acceptance"]
            .as_str()
            .is_some_and(|text| text.contains("FULL 1/1")),
        "{}",
        detail.body
    );
    server.stop();
}

/// Rows 10-15: refusal and read failures return root-free bodies while keeping
/// their status and machine-readable code.
#[cfg(unix)]
#[test]
fn run_document_errors_have_no_absolute_path() {
    let fixture = run_symlink_fixture();
    let mut server = Server::start_dashboard_only_at_repository_root(fixture.repository.path());

    // Row 10: a symlink inside the run is refused with a root-free body.
    for path in ["linkout.md", "linkin.md"] {
        let response = server.request_without_access(
            "GET",
            &format!("/api/runs/run1/evidence?path={path}"),
            None,
        );
        assert_response_has_no_leak_562(&response, &fixture, 404, "resource_not_found");
    }

    // Rows 11-12: a missing document and a missing directory component.
    for path in ["nope.md", "nodir/nope.md"] {
        let response = server.request_without_access(
            "GET",
            &format!("/api/runs/run1/evidence?path={path}"),
            None,
        );
        assert_response_has_no_leak_562(&response, &fixture, 404, "resource_not_found");
    }

    // Row 13: a missing run id.
    let missing_run =
        server.request_without_access("GET", "/api/runs/nope/evidence?path=doc.md", None);
    assert_response_has_no_leak_562(&missing_run, &fixture, 404, "resource_not_found");

    // Row 14: a report read whose run id escapes the runs root.
    let escape =
        server.request_without_access("GET", "/api/reports/view?path=linkrun/report.md", None);
    assert_response_has_no_leak_562(&escape, &fixture, 404, "resource_not_found");

    // Row 15 (D): an oversized document stays a 413 and drops the path.
    let oversized =
        server.request_without_access("GET", "/api/runs/run1/evidence?path=big.md", None);
    assert_response_has_no_leak_562(&oversized, &fixture, 413, "resource_too_large");

    server.stop();
}

/// Rows 7 and 8 (K): the reports view and the run/report/band indexes keep their
/// existing symlinked-run-id boundary.
#[cfg(unix)]
#[test]
fn run_lists_and_reports_keep_the_symlink_boundary() {
    let fixture = run_symlink_fixture();
    let mut server = Server::start_dashboard_only_at_repository_root(fixture.repository.path());

    // Row 7 (K): reports below a symlinked run id are 404; the real one is 200.
    for path in ["linkrun/report.md", "linkrun-in/measurement-report.md"] {
        let response =
            server.request_without_access("GET", &format!("/api/reports/view?path={path}"), None);
        assert_response_has_no_leak_562(&response, &fixture, 404, "resource_not_found");
    }
    let real = server.request_without_access(
        "GET",
        "/api/reports/view?path=run1/measurement-report.md",
        None,
    );
    assert_eq!(real.status, 200, "{}", real.body);
    assert_eq!(real.json()["path"], "run1/measurement-report.md");

    // Row 8 (K): the indexes list only the real run, never a symlinked id.
    let index = server.request_without_access("GET", "/api/runs", None);
    assert_eq!(index.status, 200, "{}", index.body);
    let index = index.json();
    let ids: Vec<&str> = index["runs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|run| run["id"].as_str())
        .collect();
    assert!(ids.contains(&"run1"), "{ids:?}");
    assert!(!ids.contains(&"linkrun"), "{ids:?}");
    assert!(!ids.contains(&"linkrun-in"), "{ids:?}");

    let reports = server.request_without_access("GET", "/api/reports", None);
    assert_eq!(reports.status, 200, "{}", reports.body);
    let reports = reports.json();
    let paths: Vec<&str> = reports
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|report| report["path"].as_str())
        .collect();
    assert!(paths.contains(&"run1/measurement-report.md"), "{paths:?}");
    assert!(
        !paths.iter().any(|path| path.contains("linkrun")),
        "{paths:?}"
    );

    let bands = server.request_without_access("GET", "/api/bands", None);
    assert_eq!(bands.status, 200, "{}", bands.body);
    server.stop();
}

/// Rows 3 and 4: while the run id is repeatedly swapped between a real
/// directory and an outward symlink, a detail or evidence read never returns the
/// outside acceptance body.
#[cfg(unix)]
#[test]
fn run_id_swap_never_leaks_outside_content() {
    use std::os::unix::fs::symlink;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    const RUN_ID: &str = "run1";
    let repository = tempfile::tempdir().unwrap();
    let runs_root = repository.path().join("workspace/management/runs");
    let run_root = runs_root.join(RUN_ID);
    std::fs::create_dir_all(run_root.join("evidence")).unwrap();
    std::fs::write(run_root.join("evidence/doc.md"), "inside-evidence\n").unwrap();
    std::fs::write(
        run_root.join("acceptance-sheet.md"),
        "# Acceptance\n\nStatus: PASS\n",
    )
    .unwrap();

    let outside = repository.path().join("outside");
    let run_ext = outside.join("run-ext");
    std::fs::create_dir_all(run_ext.join("evidence")).unwrap();
    std::fs::write(
        run_ext.join("evidence/doc.md"),
        format!("{SECURITY_CANARY_562}\n"),
    )
    .unwrap();
    std::fs::write(
        run_ext.join("acceptance-sheet.md"),
        format!("{SECURITY_CANARY_562}\n"),
    )
    .unwrap();

    let mut server = Server::start_dashboard_only_at_repository_root(repository.path());
    let stop = Arc::new(AtomicBool::new(false));
    let worker = {
        let stop = Arc::clone(&stop);
        let run_root = run_root.clone();
        let run_ext = run_ext.clone();
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let is_symlink = run_root
                    .symlink_metadata()
                    .map(|metadata| metadata.file_type().is_symlink())
                    .unwrap_or(false);
                if is_symlink {
                    let _ = std::fs::remove_file(&run_root);
                    let _ = std::fs::create_dir_all(run_root.join("evidence"));
                    let _ = std::fs::write(run_root.join("evidence/doc.md"), "inside-evidence\n");
                    let _ = std::fs::write(
                        run_root.join("acceptance-sheet.md"),
                        "# Acceptance\n\nStatus: PASS\n",
                    );
                } else {
                    let _ = std::fs::remove_dir_all(&run_root);
                    let _ = symlink(&run_ext, &run_root);
                }
            }
        })
    };
    let detail_endpoint = format!("/api/runs/{RUN_ID}");
    let evidence_endpoint = format!("/api/runs/{RUN_ID}/evidence?path=evidence%2Fdoc.md");
    for _ in 0..300 {
        let detail = server.request_without_access("GET", &detail_endpoint, None);
        assert!(
            !detail.body.contains(SECURITY_CANARY_562),
            "detail leaked the outside canary: {}",
            detail.body
        );
        let evidence = server.request_without_access("GET", &evidence_endpoint, None);
        assert!(
            !evidence.body.contains(SECURITY_CANARY_562),
            "evidence leaked the outside canary: {}",
            evidence.body
        );
    }
    stop.store(true, Ordering::Relaxed);
    worker.join().unwrap();
    server.stop();
}

/// Row 16 (D): the events tail 404 keeps its status and code without exposing
/// the server's absolute path.
#[cfg(unix)]
#[test]
fn session_event_tail_404_has_no_absolute_path() {
    use std::os::unix::fs::symlink;

    const SESSION_ID: &str = "018f0e32-7b80-7000-8000-000000000092";
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let run_root = workspace.join(".anvil/runs").join(SESSION_ID);
    std::fs::create_dir_all(&run_root).unwrap();
    std::fs::write(run_root.join("summary.md"), "inside summary\n").unwrap();
    let outside = temp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(
        outside.join("events.jsonl"),
        format!("{{\"event\":\"{SECURITY_CANARY_562}\"}}\n"),
    )
    .unwrap();
    symlink(outside.join("events.jsonl"), run_root.join("events.jsonl")).unwrap();

    let mut server = Server::start(
        &workspace,
        std::path::Path::new(env!("CARGO_BIN_EXE_commandagent")),
    );
    let response = server.request(
        "GET",
        &format!("/api/sessions/{SESSION_ID}/events?tail=5"),
        None,
    );
    assert_eq!(response.status, 404, "{}", response.body);
    assert_eq!(response.json()["code"], "resource_not_found");
    assert!(
        !response.body.contains(SECURITY_CANARY_562),
        "{}",
        response.body
    );
    for needle in [
        temp.path().to_string_lossy().to_string(),
        temp.path().parent().unwrap().to_string_lossy().to_string(),
    ] {
        assert!(
            !response.body.contains(&needle),
            "body leaked the absolute path {needle}: {}",
            response.body
        );
    }
    server.stop();
}

/// Row 16 (D): while the events leaf is swapped for a symlink, the read failure
/// that only the fd open sees must not put the server's absolute path in the
/// body either.
#[cfg(unix)]
#[test]
fn session_event_tail_swap_has_no_absolute_path() {
    use std::os::unix::fs::symlink;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    const SESSION_ID: &str = "018f0e32-7b80-7000-8000-000000000093";
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let run_root = workspace.join(".anvil/runs").join(SESSION_ID);
    std::fs::create_dir_all(&run_root).unwrap();
    let real = run_root.join("events.jsonl");
    std::fs::write(&real, "{\"event\":\"inside\"}\n").unwrap();
    let outside = temp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(
        outside.join("events.jsonl"),
        format!("{{\"event\":\"{SECURITY_CANARY_562}\"}}\n"),
    )
    .unwrap();

    let mut server = Server::start(
        &workspace,
        std::path::Path::new(env!("CARGO_BIN_EXE_commandagent")),
    );
    let stop = Arc::new(AtomicBool::new(false));
    let worker = {
        let stop = Arc::clone(&stop);
        let real = real.clone();
        let outside = outside.clone();
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let is_symlink = real
                    .symlink_metadata()
                    .map(|metadata| metadata.file_type().is_symlink())
                    .unwrap_or(false);
                if is_symlink {
                    let _ = std::fs::remove_file(&real);
                    let _ = std::fs::write(&real, "{\"event\":\"inside\"}\n");
                } else {
                    let _ = std::fs::remove_file(&real);
                    let _ = symlink(outside.join("events.jsonl"), &real);
                }
            }
        })
    };
    let endpoint = format!("/api/sessions/{SESSION_ID}/events?tail=1");
    let absolute = temp.path().to_string_lossy().to_string();
    for _ in 0..300 {
        let response = server.request("GET", &endpoint, None);
        assert!(
            !response.body.contains(SECURITY_CANARY_562),
            "leaked the outside canary: {}",
            response.body
        );
        assert!(
            !response.body.contains(&absolute),
            "body leaked the absolute path {absolute}: {}",
            response.body
        );
    }
    stop.store(true, Ordering::Relaxed);
    worker.join().unwrap();
    server.stop();
}
