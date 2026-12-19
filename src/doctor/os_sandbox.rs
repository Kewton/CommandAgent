//! OS sandbox availability diagnostics for `--doctor` (Issue #1362).
//!
//! The diagnosis is read-only: it calls [`crate::tools::os_sandbox::diagnose`],
//! which creates no run temporary and does not read or change the process-wide
//! sandbox state.

use std::path::Path;

use serde_json::json;

use super::{CheckStatus, DoctorCheck};
use crate::tools::os_sandbox::{self, SandboxMode, SandboxStatus};

pub(crate) const CHECK_ID: &str = "environment.os_sandbox";
const CATEGORY: &str = "environment";
const LABEL: &str = "OS sandbox";

pub(crate) fn check(
    mode: SandboxMode,
    workspace_root: &Path,
    state_dir: &Path,
    offline: bool,
    dev_server_ports: Vec<u16>,
) -> DoctorCheck {
    #[cfg(test)]
    let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire_unless_owned();
    let diagnosis =
        os_sandbox::diagnose(mode, workspace_root, state_dir, offline, dev_server_ports);
    map(&diagnosis.status)
}

fn map(status: &SandboxStatus) -> DoctorCheck {
    let backend = status.backend;
    let note = status
        .reason
        .as_deref()
        .map(single_line)
        .filter(|reason| !reason.is_empty());
    let reason = note
        .clone()
        .unwrap_or_else(|| "no reason reported".to_string());
    let available: Option<bool> = match status.mode {
        SandboxMode::Off => None,
        _ => Some(status.applied),
    };
    let details = json!({
        "mode": status.mode.as_str(),
        "backend": backend,
        "available": available,
        "applied": status.applied,
        "read_isolation": status.read_isolation,
        "reason": status.reason,
    });
    match status.mode {
        SandboxMode::Off => DoctorCheck::new(
            CHECK_ID,
            CATEGORY,
            LABEL,
            CheckStatus::Warn,
            "OS sandbox is explicitly disabled (--sandbox off); Bash and verifier commands rely on lexical checks only",
            Some(
                "remove --sandbox off to apply the OS sandbox when the backend is available"
                    .to_string(),
            ),
            details,
        ),
        SandboxMode::Required if !status.applied => DoctorCheck::new(
            CHECK_ID,
            CATEGORY,
            LABEL,
            CheckStatus::Fail,
            format!("{backend} backend unavailable: {reason}"),
            Some(
                "run on a host where the OS sandbox backend is available, or drop --sandbox required: --sandbox required makes Bash and verifier commands fail, and delegated GUI trials fail, while the backend is unavailable"
                    .to_string(),
            ),
            details,
        ),
        SandboxMode::Auto if !status.applied => DoctorCheck::new(
            CHECK_ID,
            CATEGORY,
            LABEL,
            CheckStatus::Warn,
            format!(
                "{backend} backend unavailable: {reason}; the CLI continues with lexical path checks only, and --sandbox required and delegated GUI trials are unavailable"
            ),
            Some(
                "run on a host where the OS sandbox backend is available; --sandbox auto keeps lexical checks only and leaves --sandbox required and delegated GUI trials unavailable"
                    .to_string(),
            ),
            details,
        ),
        _ => DoctorCheck::new(
            CHECK_ID,
            CATEGORY,
            LABEL,
            CheckStatus::Pass,
            note.map(|note| format!("{backend} backend available; {note}"))
                .unwrap_or_else(|| format!("{backend} backend available")),
            None,
            details,
        ),
    }
}

fn single_line(value: &str) -> String {
    value.replace(['\n', '\r'], " ")
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;
    use crate::cli::Cli;
    use crate::config::Config;
    use crate::tools::os_sandbox::{SandboxAvailability, SandboxPolicy};

    fn status(
        mode: SandboxMode,
        backend: &'static str,
        applied: bool,
        reason: Option<&str>,
    ) -> SandboxStatus {
        SandboxStatus {
            mode,
            backend,
            applied,
            read_isolation: applied,
            reason: reason.map(str::to_string),
        }
    }

    #[test]
    fn available_backend_passes_with_its_name_and_limits() {
        let check = map(&status(
            SandboxMode::Auto,
            "seatbelt",
            true,
            Some("read isolation applied"),
        ));

        assert_eq!(check.id, CHECK_ID);
        assert_eq!(check.category, CATEGORY);
        assert_eq!(check.status, CheckStatus::Pass);
        assert!(check.message.contains("seatbelt"), "{}", check.message);
        assert!(
            check.message.contains("read isolation applied"),
            "{}",
            check.message
        );
        assert_eq!(check.details["backend"], "seatbelt");
        assert_eq!(check.details["available"], true);
        assert_eq!(check.details["applied"], true);
        assert_eq!(check.details["mode"], "auto");
        assert!(check.remediation.is_none());
    }

    #[test]
    fn unavailable_required_fails_with_remediation_for_required_and_gui_delegation() {
        let check = map(&status(
            SandboxMode::Required,
            "landlock",
            false,
            Some("kernel 5.4 has no Landlock ABI"),
        ));

        assert_eq!(check.status, CheckStatus::Fail);
        assert!(check.message.contains("landlock"), "{}", check.message);
        assert!(
            check.message.contains("no Landlock ABI"),
            "{}",
            check.message
        );
        let remediation = check.remediation.as_deref().unwrap();
        assert!(remediation.contains("--sandbox required"), "{remediation}");
        assert!(remediation.contains("GUI"), "{remediation}");
        assert_eq!(check.details["available"], false);
    }

    #[test]
    fn unavailable_auto_warns_about_lexical_checks_and_unavailable_features() {
        let check = map(&status(
            SandboxMode::Auto,
            "seatbelt",
            false,
            Some("nested sandbox rc=71"),
        ));

        assert_eq!(check.status, CheckStatus::Warn);
        assert!(
            check.message.contains("nested sandbox rc=71"),
            "{}",
            check.message
        );
        assert!(
            check.message.contains("lexical path checks only"),
            "{}",
            check.message
        );
        assert!(
            check.message.contains("--sandbox required"),
            "{}",
            check.message
        );
        assert!(check.message.contains("GUI"), "{}", check.message);
        assert!(
            check
                .remediation
                .as_deref()
                .unwrap()
                .contains("--sandbox auto")
        );
        assert_eq!(check.details["available"], false);
    }

    #[test]
    fn off_warns_that_the_sandbox_is_explicitly_disabled() {
        let check = map(&status(SandboxMode::Off, "seatbelt", false, None));

        assert_eq!(check.status, CheckStatus::Warn);
        assert!(check.message.contains("--sandbox off"), "{}", check.message);
        assert!(check.message.contains("disabled"), "{}", check.message);
        assert_eq!(check.details["mode"], "off");
        assert!(check.details["available"].is_null());
        assert!(check.remediation.is_some());
    }

    #[test]
    fn consistent_status_agrees_with_diagnosis_of_an_explicit_host_free_state() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let dir = tempfile::tempdir().unwrap();
        let policy = SandboxPolicy::new(dir.path(), &dir.path().join("tmp"));
        let available = os_sandbox::diagnosis_for_test(
            SandboxMode::Auto,
            policy.clone(),
            SandboxAvailability::Available,
        );
        let unavailable = os_sandbox::diagnosis_for_test(
            SandboxMode::Auto,
            policy,
            SandboxAvailability::Unavailable("probe failed".to_string()),
        );

        assert_eq!(map(&available.status).status, CheckStatus::Pass);
        let warn = map(&unavailable.status);
        assert_eq!(warn.status, CheckStatus::Warn);
        assert!(warn.message.contains("probe failed"), "{}", warn.message);
    }

    #[test]
    fn repl_doctor_diagnose_uses_auto_sandbox_mode() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_string_lossy().into_owned();
        let state_dir = dir.path().join("state").to_string_lossy().into_owned();
        let cli = <Cli as Parser>::parse_from([
            "commandagent",
            "--cwd",
            &cwd,
            "--state-dir",
            &state_dir,
            "--provider",
            "gemini",
            "--model",
            "gemini-test",
        ]);
        let config = Config::from_cli(cli).unwrap();
        let report = super::super::diagnose(&config);
        let check = report
            .checks
            .iter()
            .find(|check| check.id == CHECK_ID)
            .expect("the environment.os_sandbox check");
        assert_eq!(check.category, CATEGORY);
        assert_eq!(check.details["mode"], "auto");
    }

    #[test]
    fn diagnosis_creates_no_temporary_directory_or_sandbox_state() {
        let _state = crate::tools::os_sandbox::SandboxTestState::acquire();
        let workspace = tempfile::tempdir().unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        assert!(os_sandbox::status().is_none());

        for mode in [SandboxMode::Off, SandboxMode::Auto, SandboxMode::Required] {
            let check = check(mode, workspace.path(), state_dir.path(), false, Vec::new());
            assert_eq!(check.id, CHECK_ID);
            assert!(
                !state_dir.path().join("sandbox").exists(),
                "diagnosis must not create the sandbox run directory"
            );
            assert_eq!(
                std::fs::read_dir(state_dir.path()).unwrap().count(),
                0,
                "diagnosis must not write below the state directory"
            );
            assert!(
                os_sandbox::status().is_none(),
                "diagnosis must not install process-wide sandbox state"
            );
        }
    }
}
