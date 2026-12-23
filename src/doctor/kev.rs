//! Opt-in CommandKev / `request_pattern = "jev"` reachability check for `--doctor`
//! (Issue #1362).
//!
//! The check is emitted only when CommandKev or `request_pattern = "jev"` is
//! explicitly enabled, so the default `--doctor` output and the pre-#1013
//! golden are unchanged when everything is off. Environment variables are read
//! through the injected seam so tests do not mutate the process environment.
//! The reachability probe is refused by the same run-budget gate as the doctor
//! provider checks, and is skipped when configuration did not resolve.

use std::path::Path;
use std::time::Duration;

use serde_json::json;

use super::{CheckStatus, DoctorCheck};
use crate::cli::RequestPatternArg;
use crate::config::Config;
use crate::minimal_loop::request_pattern::{RequestPatternMode, settings, systemone_target};
use crate::structured_budget::entry::{
    EntryRefusal, Unmetered, refuse, refuse_a_control_named_as_key,
    refuse_a_control_the_start_takes,
};

pub(crate) const CHECK_ID: &str = "provider.kev_reachability";
const CATEGORY: &str = "provider";
const LABEL: &str = "CommandKev";
const KEV_ENABLED_ENV: &str = "KEV_ENABLED";
const KEV_BASE_URL_ENV: &str = "KEV_BASE_URL";
const DEFAULT_KEV_BASE_URL: &str = "http://127.0.0.1:18081";
const KEV_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

struct Target {
    source: &'static str,
    name: &'static str,
    url: String,
    timeout: Duration,
    no_proxy: bool,
}

enum ProbeOutcome {
    Response(u16),
    Timeout,
    Transport,
}

#[derive(Debug, Clone, Copy)]
struct Activation {
    kev_sidecar: bool,
    request_pattern_jev: bool,
}

impl Activation {
    fn enabled(self) -> bool {
        self.kev_sidecar || self.request_pattern_jev
    }

    fn source(self) -> &'static str {
        if self.request_pattern_jev {
            "request_pattern"
        } else {
            "kev"
        }
    }

    fn unmetered(self) -> Unmetered {
        if self.request_pattern_jev {
            Unmetered::RequestPattern
        } else if self.kev_sidecar {
            Unmetered::KevSidecar
        } else {
            Unmetered::ProviderCheck
        }
    }
}

pub(crate) fn check_for_cli(
    root: &Path,
    config: Option<&Config>,
    cli_enable_kev: bool,
    request_pattern_flag: Option<RequestPatternArg>,
    offline: bool,
) -> Option<DoctorCheck> {
    gated_check(
        root,
        config,
        cli_enable_kev,
        request_pattern_flag,
        offline,
        &|name| std::env::var(name).ok(),
    )
}

#[cfg(test)]
pub(crate) fn check(
    root: &Path,
    cli_enable_kev: bool,
    request_pattern_flag: Option<RequestPatternArg>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Option<DoctorCheck> {
    check_with_probe(
        root,
        cli_enable_kev,
        request_pattern_flag,
        false,
        env,
        &probe,
    )
}

#[cfg(test)]
fn check_with_probe(
    root: &Path,
    cli_enable_kev: bool,
    request_pattern_flag: Option<RequestPatternArg>,
    offline: bool,
    env: &dyn Fn(&str) -> Option<String>,
    probe_fn: &dyn Fn(&Target) -> ProbeOutcome,
) -> Option<DoctorCheck> {
    let activation = activation(root, cli_enable_kev, request_pattern_flag, env);
    activation
        .enabled()
        .then(|| probe_check_with(root, &activation, offline, env, probe_fn))
}

fn gated_check(
    root: &Path,
    config: Option<&Config>,
    cli_enable_kev: bool,
    request_pattern_flag: Option<RequestPatternArg>,
    offline: bool,
    env: &dyn Fn(&str) -> Option<String>,
) -> Option<DoctorCheck> {
    let activation = activation(root, cli_enable_kev, request_pattern_flag, env);
    if !activation.enabled() {
        return None;
    }
    let config = config?;
    let controls =
        refuse_a_control_named_as_key(config).and_then(|()| refuse_a_control_the_start_takes());
    match (refuse(activation.unmetered()), controls) {
        (Ok(()), Ok(())) => Some(probe_check(root, &activation, offline, env)),
        (Err(refusal), _) => Some(refused_check(
            activation,
            refusal,
            "reachability was not checked because a run budget is selected, so nothing would count the probe",
            "check the reachability in a process with no run budget selected",
        )),
        (Ok(()), Err(refusal)) => Some(refused_check(
            activation,
            refusal,
            "reachability was not checked because the key's variable is a control of the run budget",
            "name the key with a variable of its own, then rerun --doctor",
        )),
    }
}

fn activation(
    root: &Path,
    cli_enable_kev: bool,
    request_pattern_flag: Option<RequestPatternArg>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Activation {
    let kev_sidecar = cli_enable_kev || env(KEV_ENABLED_ENV).is_some_and(|value| truthy(&value));
    let request_pattern_jev = settings(request_pattern_flag, root)
        .ok()
        .is_some_and(|settings| settings.mode == RequestPatternMode::Jev);
    Activation {
        kev_sidecar,
        request_pattern_jev,
    }
}

fn truthy(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

fn probe_check(
    root: &Path,
    activation: &Activation,
    offline: bool,
    env: &dyn Fn(&str) -> Option<String>,
) -> DoctorCheck {
    probe_check_with(root, activation, offline, env, &probe)
}

fn probe_check_with(
    root: &Path,
    activation: &Activation,
    offline: bool,
    env: &dyn Fn(&str) -> Option<String>,
    probe_fn: &dyn Fn(&Target) -> ProbeOutcome,
) -> DoctorCheck {
    if activation.request_pattern_jev {
        return match systemone_target(root) {
            Ok(target) => reachability_check_with(
                &Target {
                    source: "request_pattern",
                    name: "request-pattern endpoint",
                    url: target.endpoint,
                    timeout: target.timeout,
                    no_proxy: offline,
                },
                offline,
                probe_fn,
            ),
            Err(_) => configuration_error_check(),
        };
    }
    let base_url = env(KEV_BASE_URL_ENV)
        .map(|value| value.trim().trim_end_matches('/').to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_KEV_BASE_URL.to_string());
    reachability_check_with(
        &Target {
            source: "kev",
            name: "CommandKev server",
            url: base_url,
            timeout: KEV_PROBE_TIMEOUT,
            no_proxy: true,
        },
        offline,
        probe_fn,
    )
}

fn probe_timeout(timeout: Duration) -> Duration {
    timeout.min(MAX_PROBE_TIMEOUT)
}

fn probe(target: &Target) -> ProbeOutcome {
    let timeout = probe_timeout(target.timeout);
    let mut builder = reqwest::blocking::Client::builder()
        .connect_timeout(timeout)
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none());
    if target.no_proxy {
        builder = builder.no_proxy();
    }
    let Ok(client) = builder.build() else {
        return ProbeOutcome::Transport;
    };
    match client.get(&target.url).send() {
        Ok(response) => ProbeOutcome::Response(response.status().as_u16()),
        Err(error) if error.is_timeout() => ProbeOutcome::Timeout,
        Err(_) => ProbeOutcome::Transport,
    }
}

fn offline_target_allowed(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    matches!(parsed.scheme(), "http" | "https") && crate::onboarding::detect::is_loopback(&parsed)
}

fn offline_skipped_check(target: &Target) -> DoctorCheck {
    DoctorCheck::new(
        CHECK_ID,
        CATEGORY,
        LABEL,
        CheckStatus::Warn,
        format!(
            "{} reachability was not checked because the session is offline",
            target.name
        ),
        Some(format!(
            "rerun --doctor without --offline to check {} reachability",
            target.name
        )),
        json!({
            "enabled": true,
            "source": target.source,
            "reachable": null,
            "status": null,
            "checked": false,
            "skipped_reason": "offline",
        }),
    )
}

fn reachability_check_with(
    target: &Target,
    offline: bool,
    probe_fn: &dyn Fn(&Target) -> ProbeOutcome,
) -> DoctorCheck {
    if offline && !offline_target_allowed(&target.url) {
        return offline_skipped_check(target);
    }
    match probe_fn(target) {
        ProbeOutcome::Response(status) if (200..500).contains(&status) => DoctorCheck::new(
            CHECK_ID,
            CATEGORY,
            LABEL,
            CheckStatus::Pass,
            format!("{} reachable (HTTP {status})", target.name),
            None,
            json!({
                "enabled": true,
                "source": target.source,
                "reachable": true,
                "status": status,
            }),
        ),
        ProbeOutcome::Response(status) => DoctorCheck::new(
            CHECK_ID,
            CATEGORY,
            LABEL,
            CheckStatus::Warn,
            format!("{} reachable but returned HTTP {status}", target.name),
            Some(format!(
                "check the {} health and rerun --doctor",
                target.name
            )),
            json!({
                "enabled": true,
                "source": target.source,
                "reachable": true,
                "status": status,
            }),
        ),
        ProbeOutcome::Timeout => unreachable_check(target, "timeout"),
        ProbeOutcome::Transport => unreachable_check(target, "transport"),
    }
}

fn unreachable_check(target: &Target, error: &str) -> DoctorCheck {
    DoctorCheck::new(
        CHECK_ID,
        CATEGORY,
        LABEL,
        CheckStatus::Warn,
        format!("{} unreachable ({error})", target.name),
        Some(unreachable_remediation(target.source)),
        json!({
            "enabled": true,
            "source": target.source,
            "reachable": false,
            "status": null,
            "error": error,
        }),
    )
}

fn unreachable_remediation(source: &str) -> String {
    if source == "request_pattern" {
        "start the request_pattern server or fix request_pattern_endpoint, then rerun --doctor"
            .to_string()
    } else {
        "start the CommandKev server or fix KEV_BASE_URL, then rerun --doctor".to_string()
    }
}

fn refused_check(
    activation: Activation,
    refusal: EntryRefusal,
    message: &'static str,
    remediation: &'static str,
) -> DoctorCheck {
    DoctorCheck::new(
        CHECK_ID,
        CATEGORY,
        LABEL,
        CheckStatus::Warn,
        message,
        Some(remediation.to_string()),
        json!({
            "enabled": true,
            "source": activation.source(),
            "reachable": null,
            "status": null,
            "checked": false,
            "refusal": refusal.to_string(),
        }),
    )
}

fn configuration_error_check() -> DoctorCheck {
    DoctorCheck::new(
        CHECK_ID,
        CATEGORY,
        LABEL,
        CheckStatus::Warn,
        "request_pattern endpoint could not be resolved",
        Some(
            "fix request_pattern_endpoint, request_pattern_model, or request_pattern_timeout_secs, then rerun --doctor"
                .to_string(),
        ),
        json!({
            "enabled": true,
            "source": "request_pattern",
            "reachable": null,
            "status": null,
        }),
    )
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::time::Instant;

    use super::*;

    const CHILD_MARKER: &str = "COMMANDAGENT_ISSUE1362_KEV_TEST_CHILD";
    const OFF_CONFIG: &str = "request_pattern = \"off\"\nrequest_pattern_threshold = 0.8\n";
    const MOCK_ACCEPT_TIMEOUT: Duration = Duration::from_secs(10);

    fn is_child() -> bool {
        std::env::var_os(CHILD_MARKER).is_some()
    }

    fn run_in_temp_home(name: &str) {
        run_in_temp_home_with_env(name, &[]);
    }

    fn run_in_temp_home_with_env(name: &str, envs: &[(&str, &str)]) {
        let home = tempfile::tempdir().unwrap();
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                &format!("doctor::kev::tests::{name}"),
                "--nocapture",
                "--test-threads=1",
            ])
            .env_clear()
            .env("HOME", home.path())
            .env(CHILD_MARKER, "1");
        for (key, value) in envs {
            command.env(key, value);
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{name} failed in a temporary HOME\n--- stdout\n{}\n--- stderr\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn resolved_config(root: &Path) -> Config {
        let cwd = root.to_string_lossy().into_owned();
        let state_dir = root.join("state").to_string_lossy().into_owned();
        let cli = <crate::cli::Cli as clap::Parser>::parse_from([
            "commandagent",
            "--cwd",
            &cwd,
            "--state-dir",
            &state_dir,
        ]);
        Config::from_cli(cli).unwrap()
    }

    fn assert_offline_skipped(check: &DoctorCheck, source: &str, secrets: &[&str]) {
        assert_eq!(check.id, CHECK_ID);
        assert_eq!(check.category, CATEGORY);
        assert_eq!(check.status, CheckStatus::Warn);
        assert_eq!(check.details["enabled"], true);
        assert_eq!(check.details["source"], source);
        assert!(check.details["reachable"].is_null());
        assert_eq!(check.details["status"], serde_json::Value::Null);
        assert_eq!(check.details["checked"], false);
        assert_eq!(check.details["skipped_reason"], "offline");
        assert!(!check.message.contains("http"), "{}", check.message);
        let rendered = serde_json::to_string(check).unwrap();
        let remediation = check.remediation.as_deref().unwrap_or_default();
        assert!(!remediation.contains("http"), "{remediation}");
        for secret in secrets {
            assert!(!rendered.contains(secret), "{secret} leaked: {rendered}");
        }
    }

    fn accept_until(listener: &TcpListener, timeout: Duration) -> Option<TcpStream> {
        let deadline = Instant::now() + timeout;
        loop {
            match listener.accept() {
                Ok((stream, _)) => return Some(stream),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        return None;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => return None,
            }
        }
    }

    fn mock_http(status: u16, body: &'static str) -> (String, std::thread::JoinHandle<()>) {
        mock_http_on("127.0.0.1:0", status, body)
    }

    fn mock_http_on(
        bind: &str,
        status: u16,
        body: &'static str,
    ) -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind(bind).unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let Some(mut stream) = accept_until(&listener, MOCK_ACCEPT_TIMEOUT) else {
                return;
            };
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut request = [0u8; 4096];
            let _ = stream.read(&mut request);
            let response = format!(
                "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
        });
        (format!("http://{address}"), handle)
    }

    fn write_config(root: &Path, body: &str) {
        let dir = root.join(".commandagent");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.toml"), body).unwrap();
    }

    #[test]
    fn disabled_by_default_emits_no_check() {
        if !is_child() {
            return run_in_temp_home("disabled_by_default_emits_no_check");
        }
        let root = tempfile::tempdir().unwrap();
        write_config(root.path(), OFF_CONFIG);
        assert!(
            check(root.path(), false, None, &|_| None).is_none(),
            "disabled must emit zero checks"
        );
        let env = |name: &str| (name == KEV_ENABLED_ENV).then(|| "0".to_string());
        assert!(check(root.path(), false, None, &env).is_none());
    }

    #[test]
    fn cli_flag_enables_a_read_only_probe_of_the_configured_kev_server() {
        if !is_child() {
            return run_in_temp_home(
                "cli_flag_enables_a_read_only_probe_of_the_configured_kev_server",
            );
        }
        let (url, server) = mock_http(200, "{}");
        let env = move |name: &str| (name == KEV_BASE_URL_ENV).then(|| url.clone());
        let root = tempfile::tempdir().unwrap();
        write_config(root.path(), OFF_CONFIG);

        let check = check(root.path(), true, None, &env).expect("enabled by --enable-kev");
        server.join().unwrap();

        assert_eq!(check.id, CHECK_ID);
        assert_eq!(check.category, CATEGORY);
        assert_eq!(check.status, CheckStatus::Pass);
        assert_eq!(check.details["source"], "kev");
        assert_eq!(check.details["reachable"], true);
        assert_eq!(check.details["status"], 200);
        assert!(check.message.contains("reachable"), "{}", check.message);
    }

    #[test]
    fn kev_enabled_env_enables_and_probes_kev_base_url() {
        if !is_child() {
            return run_in_temp_home("kev_enabled_env_enables_and_probes_kev_base_url");
        }
        let (url, server) = mock_http(200, "{}");
        let env = move |name: &str| match name {
            KEV_ENABLED_ENV => Some("1".to_string()),
            KEV_BASE_URL_ENV => Some(url.clone()),
            _ => None,
        };
        let root = tempfile::tempdir().unwrap();
        write_config(root.path(), OFF_CONFIG);

        let check = check(root.path(), false, None, &env).expect("enabled by KEV_ENABLED=1");
        server.join().unwrap();

        assert_eq!(check.id, CHECK_ID);
        assert_eq!(check.status, CheckStatus::Pass);
        assert_eq!(check.details["source"], "kev");
        assert_eq!(check.details["reachable"], true);
    }

    #[test]
    fn request_pattern_jev_is_enabled_and_probes_its_configured_endpoint() {
        if !is_child() {
            return run_in_temp_home(
                "request_pattern_jev_is_enabled_and_probes_its_configured_endpoint",
            );
        }
        let (url, server) = mock_http(200, "{}");
        let root = tempfile::tempdir().unwrap();
        write_config(
            root.path(),
            &format!(
                "request_pattern = \"jev\"\nrequest_pattern_threshold = 0.8\nrequest_pattern_endpoint = \"{url}/v1/systemone\"\n"
            ),
        );

        let check = check(root.path(), false, None, &|_| None)
            .expect("request_pattern = jev enables the check");
        server.join().unwrap();

        assert_eq!(check.id, CHECK_ID);
        assert_eq!(check.category, CATEGORY);
        assert_eq!(check.status, CheckStatus::Pass);
        assert_eq!(check.details["source"], "request_pattern");
        assert_eq!(check.details["reachable"], true);
        assert_eq!(check.details["status"], 200);
        assert!(
            check.message.contains("request-pattern endpoint"),
            "{}",
            check.message
        );
    }

    #[test]
    fn request_pattern_flag_enables_and_probes_the_configured_endpoint() {
        if !is_child() {
            return run_in_temp_home(
                "request_pattern_flag_enables_and_probes_the_configured_endpoint",
            );
        }
        let (url, server) = mock_http(200, "{}");
        let root = tempfile::tempdir().unwrap();
        write_config(
            root.path(),
            &format!(
                "request_pattern = \"off\"\nrequest_pattern_threshold = 0.8\nrequest_pattern_endpoint = \"{url}/v1/systemone\"\n"
            ),
        );

        let check = check(root.path(), false, Some(RequestPatternArg::Jev), &|_| None)
            .expect("--request-pattern jev enables the check");
        server.join().unwrap();

        assert_eq!(check.status, CheckStatus::Pass);
        assert_eq!(check.details["source"], "request_pattern");
    }

    #[test]
    fn configuration_error_warns_without_echoing_the_value() {
        if !is_child() {
            return run_in_temp_home("configuration_error_warns_without_echoing_the_value");
        }
        let root = tempfile::tempdir().unwrap();
        write_config(
            root.path(),
            "request_pattern = \"jev\"\nrequest_pattern_threshold = 0.8\nrequest_pattern_endpoint = \"http://user:issue1362-secret@127.0.0.1:9/v1/systemone\"\n",
        );

        let check = check(root.path(), false, None, &|_| None).expect("enabled by request_pattern");
        assert_eq!(check.id, CHECK_ID);
        assert_eq!(check.status, CheckStatus::Warn);
        assert_eq!(check.details["source"], "request_pattern");
        assert!(check.details["reachable"].is_null());
        assert_eq!(check.details["status"], serde_json::Value::Null);
        assert!(
            check.message.contains("could not be resolved"),
            "{}",
            check.message
        );
        let rendered = serde_json::to_string(&check).unwrap();
        assert!(!rendered.contains("issue1362-secret"), "{rendered}");
    }

    #[test]
    fn enabled_check_is_skipped_when_configuration_did_not_resolve() {
        if !is_child() {
            return run_in_temp_home("enabled_check_is_skipped_when_configuration_did_not_resolve");
        }
        let root = tempfile::tempdir().unwrap();
        write_config(root.path(), OFF_CONFIG);
        let env = |name: &str| (name == KEV_BASE_URL_ENV).then(|| "http://127.0.0.1:9".to_string());
        assert!(
            gated_check(root.path(), None, true, None, false, &env).is_none(),
            "configuration that did not resolve must not probe"
        );
    }

    #[test]
    fn unreachable_endpoint_warns_without_echoing_the_configured_url() {
        if !is_child() {
            return run_in_temp_home(
                "unreachable_endpoint_warns_without_echoing_the_configured_url",
            );
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            if let Some(stream) = accept_until(&listener, MOCK_ACCEPT_TIMEOUT) {
                drop(stream);
            }
        });
        let url = format!("http://{address}/secret-token-path?token=issue1362");
        let env = move |name: &str| match name {
            KEV_ENABLED_ENV => Some("1".to_string()),
            KEV_BASE_URL_ENV => Some(url.clone()),
            _ => None,
        };
        let root = tempfile::tempdir().unwrap();
        write_config(root.path(), OFF_CONFIG);

        let check = check(root.path(), false, None, &env).expect("enabled");
        server.join().unwrap();

        assert_eq!(check.status, CheckStatus::Warn);
        assert_eq!(check.details["reachable"], false);
        let rendered = serde_json::to_string(&check).unwrap();
        assert!(
            !rendered.contains("secret-token-path"),
            "the configured URL must not be echoed: {rendered}"
        );
        assert!(!rendered.contains("issue1362"), "{rendered}");
        assert!(check.message.contains("unreachable"), "{}", check.message);
    }

    #[test]
    fn server_error_reports_reachable_but_warns() {
        if !is_child() {
            return run_in_temp_home("server_error_reports_reachable_but_warns");
        }
        let (url, server) = mock_http(503, "{}");
        let env = move |name: &str| match name {
            KEV_ENABLED_ENV => Some("1".to_string()),
            KEV_BASE_URL_ENV => Some(url.clone()),
            _ => None,
        };
        let root = tempfile::tempdir().unwrap();
        write_config(root.path(), OFF_CONFIG);

        let check = check(root.path(), false, None, &env).expect("enabled");
        server.join().unwrap();

        assert_eq!(check.status, CheckStatus::Warn);
        assert_eq!(check.details["reachable"], true);
        assert_eq!(check.details["status"], 503);
        assert!(check.message.contains("HTTP 503"), "{}", check.message);
    }

    #[test]
    fn probe_timeout_is_capped() {
        assert_eq!(
            probe_timeout(Duration::from_secs(60)),
            Duration::from_secs(5)
        );
        assert_eq!(
            probe_timeout(Duration::from_secs(2)),
            Duration::from_secs(2)
        );
    }

    #[test]
    fn offline_non_loopback_targets_are_skipped_without_probing() {
        if !is_child() {
            return run_in_temp_home("offline_non_loopback_targets_are_skipped_without_probing");
        }
        let root = tempfile::tempdir().unwrap();
        write_config(root.path(), OFF_CONFIG);

        let kev_url =
            "http://user:issue1456-secret@192.0.2.10:18081/secret-path?token=issue1456-query";
        let kev_env = move |name: &str| match name {
            KEV_ENABLED_ENV => Some("1".to_string()),
            KEV_BASE_URL_ENV => Some(kev_url.to_string()),
            _ => None,
        };
        let calls = std::cell::Cell::new(0);
        let probe_fn = |_target: &Target| {
            calls.set(calls.get() + 1);
            ProbeOutcome::Response(200)
        };
        let check =
            check_with_probe(root.path(), false, None, true, &kev_env, &probe_fn).expect("enabled");
        assert_eq!(
            calls.get(),
            0,
            "offline must not probe a non-loopback KEV target"
        );
        assert_offline_skipped(
            &check,
            "kev",
            &["192.0.2.10", "secret-path", "issue1456", "user:"],
        );

        let rp_root = tempfile::tempdir().unwrap();
        write_config(
            rp_root.path(),
            "request_pattern = \"jev\"\nrequest_pattern_threshold = 0.8\nrequest_pattern_endpoint = \"http://192.0.2.11:8009/secret-systemone?token=issue1456-rp\"\n",
        );
        let calls = std::cell::Cell::new(0);
        let probe_fn = |_target: &Target| {
            calls.set(calls.get() + 1);
            ProbeOutcome::Response(200)
        };
        let check = check_with_probe(rp_root.path(), false, None, true, &|_| None, &probe_fn)
            .expect("enabled");
        assert_eq!(
            calls.get(),
            0,
            "offline must not probe a non-loopback endpoint"
        );
        assert_offline_skipped(
            &check,
            "request_pattern",
            &["192.0.2.11", "secret-systemone", "issue1456"],
        );

        let default_root = tempfile::tempdir().unwrap();
        write_config(
            default_root.path(),
            "request_pattern = \"jev\"\nrequest_pattern_threshold = 0.8\n",
        );
        let calls = std::cell::Cell::new(0);
        let probe_fn = |_target: &Target| {
            calls.set(calls.get() + 1);
            ProbeOutcome::Response(200)
        };
        let check = check_with_probe(default_root.path(), false, None, true, &|_| None, &probe_fn)
            .expect("enabled");
        assert_eq!(
            calls.get(),
            0,
            "offline must not probe the default endpoint"
        );
        assert_offline_skipped(&check, "request_pattern", &["http://", "https://"]);
    }

    #[test]
    fn offline_unparseable_or_non_http_kev_base_url_is_skipped() {
        if !is_child() {
            return run_in_temp_home("offline_unparseable_or_non_http_kev_base_url_is_skipped");
        }
        let root = tempfile::tempdir().unwrap();
        write_config(root.path(), OFF_CONFIG);
        for (url, secret) in [
            ("not a url issue1456", "issue1456"),
            ("ftp://192.0.2.20/secret-ftp", "192.0.2.20"),
            ("http://", "http://"),
        ] {
            let calls = std::cell::Cell::new(0);
            let probe_fn = |_target: &Target| {
                calls.set(calls.get() + 1);
                ProbeOutcome::Response(200)
            };
            let env = |name: &str| match name {
                KEV_ENABLED_ENV => Some("1".to_string()),
                KEV_BASE_URL_ENV => Some(url.to_string()),
                _ => None,
            };
            let check =
                check_with_probe(root.path(), false, None, true, &env, &probe_fn).expect("enabled");
            assert_eq!(calls.get(), 0, "offline must not probe {url}");
            assert_offline_skipped(&check, "kev", &[secret]);
        }
    }

    #[test]
    fn offline_loopback_targets_are_probed_and_pass() {
        if !is_child() {
            return run_in_temp_home("offline_loopback_targets_are_probed_and_pass");
        }
        let root = tempfile::tempdir().unwrap();
        write_config(root.path(), OFF_CONFIG);

        let (url, server) = mock_http(200, "{}");
        let env = move |name: &str| match name {
            KEV_ENABLED_ENV => Some("1".to_string()),
            KEV_BASE_URL_ENV => Some(url.clone()),
            _ => None,
        };
        let check =
            check_with_probe(root.path(), false, None, true, &env, &probe).expect("enabled");
        server.join().unwrap();
        assert_eq!(check.status, CheckStatus::Pass);
        assert_eq!(check.details["source"], "kev");
        assert_eq!(check.details["reachable"], true);

        let (url, server) = mock_http_on("localhost:0", 200, "{}");
        let port = reqwest::Url::parse(&url).unwrap().port().unwrap();
        let localhost_url = format!("http://localhost:{port}");
        let env = move |name: &str| match name {
            KEV_ENABLED_ENV => Some("1".to_string()),
            KEV_BASE_URL_ENV => Some(localhost_url.clone()),
            _ => None,
        };
        let check =
            check_with_probe(root.path(), false, None, true, &env, &probe).expect("enabled");
        server.join().unwrap();
        assert_eq!(check.status, CheckStatus::Pass);
        assert_eq!(check.details["reachable"], true);

        let rp_root = tempfile::tempdir().unwrap();
        let (url, server) = mock_http(200, "{}");
        write_config(
            rp_root.path(),
            &format!(
                "request_pattern = \"jev\"\nrequest_pattern_threshold = 0.8\nrequest_pattern_endpoint = \"{url}/v1/systemone\"\n"
            ),
        );
        let check = check_with_probe(rp_root.path(), false, None, true, &|_| None, &probe)
            .expect("enabled");
        server.join().unwrap();
        assert_eq!(check.status, CheckStatus::Pass);
        assert_eq!(check.details["source"], "request_pattern");
        assert_eq!(check.details["reachable"], true);
    }

    #[test]
    fn offline_loopback_probe_ignores_proxy_environment() {
        if !is_child() {
            let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
            let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
            run_in_temp_home_with_env(
                "offline_loopback_probe_ignores_proxy_environment",
                &[("HTTP_PROXY", &proxy_url)],
            );
            proxy.set_nonblocking(true).unwrap();
            assert!(
                accept_until(&proxy, Duration::from_millis(200)).is_none(),
                "an offline loopback probe must not use HTTP_PROXY"
            );
            return;
        }
        let root = tempfile::tempdir().unwrap();
        write_config(root.path(), OFF_CONFIG);

        let (url, server) = mock_http(200, "{}");
        let env = move |name: &str| match name {
            KEV_ENABLED_ENV => Some("1".to_string()),
            KEV_BASE_URL_ENV => Some(url.clone()),
            _ => None,
        };
        let check =
            check_with_probe(root.path(), false, None, true, &env, &probe).expect("enabled");
        server.join().unwrap();
        assert_eq!(check.status, CheckStatus::Pass);

        let rp_root = tempfile::tempdir().unwrap();
        let (url, server) = mock_http(200, "{}");
        write_config(
            rp_root.path(),
            &format!(
                "request_pattern = \"jev\"\nrequest_pattern_threshold = 0.8\nrequest_pattern_endpoint = \"{url}/v1/systemone\"\n"
            ),
        );
        let check = check_with_probe(rp_root.path(), false, None, true, &|_| None, &probe)
            .expect("enabled");
        server.join().unwrap();
        assert_eq!(check.status, CheckStatus::Pass);
        assert_eq!(check.details["source"], "request_pattern");
    }

    #[test]
    fn offline_keeps_the_request_pattern_configuration_error() {
        if !is_child() {
            return run_in_temp_home("offline_keeps_the_request_pattern_configuration_error");
        }
        let root = tempfile::tempdir().unwrap();
        write_config(
            root.path(),
            "request_pattern = \"jev\"\nrequest_pattern_threshold = 0.8\nrequest_pattern_endpoint = \"ftp://user:issue1456-secret@127.0.0.1:9/v1/systemone\"\n",
        );
        let check = check_with_probe(root.path(), false, None, true, &|_| None, &probe)
            .expect("enabled by request_pattern");
        assert_eq!(check.status, CheckStatus::Warn);
        assert_eq!(check.details["source"], "request_pattern");
        assert!(check.details["reachable"].is_null());
        assert_eq!(check.details["status"], serde_json::Value::Null);
        assert!(check.details.get("skipped_reason").is_none());
        assert!(
            check.message.contains("could not be resolved"),
            "{}",
            check.message
        );
        let rendered = serde_json::to_string(&check).unwrap();
        assert!(!rendered.contains("issue1456-secret"), "{rendered}");
    }

    #[test]
    fn offline_keeps_the_run_budget_refusal_output() {
        if !is_child() {
            return run_in_temp_home_with_env(
                "offline_keeps_the_run_budget_refusal_output",
                &[("COMMANDAGENT_RUN_BUDGET", "wallet-1456")],
            );
        }
        let root = tempfile::tempdir().unwrap();
        write_config(root.path(), OFF_CONFIG);
        let config = resolved_config(root.path());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let env = move |name: &str| match name {
            KEV_ENABLED_ENV => Some("1".to_string()),
            KEV_BASE_URL_ENV => Some(url.clone()),
            _ => None,
        };

        let offline =
            gated_check(root.path(), Some(&config), false, None, true, &env).expect("enabled");
        let online =
            gated_check(root.path(), Some(&config), false, None, false, &env).expect("enabled");

        assert!(
            accept_until(&listener, Duration::from_millis(200)).is_none(),
            "a budget refusal must not probe"
        );
        assert_eq!(offline.status, CheckStatus::Warn);
        assert_eq!(offline.message, online.message);
        assert_eq!(offline.remediation, online.remediation);
        assert_eq!(offline.details, online.details);
        assert_eq!(offline.details["checked"], false);
        assert!(offline.details.get("skipped_reason").is_none());
        assert!(
            offline.details["refusal"]
                .as_str()
                .unwrap_or_default()
                .contains("run budget"),
            "{}",
            offline.details
        );
    }
}
