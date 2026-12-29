//! macOS Seatbelt backend (Issue #655, stage 1a; read isolation in Issue #657,
//! stage 2; offline network confinement in Issue #658, stage 3).
//!
//! Applies a write-confinement profile and, since #657, a read-confinement
//! layer through `sandbox-exec`. The profile is assembled from a constant; every
//! location travels only as a `-D` parameter, so no path is embedded in the
//! profile text. `(allow default)` keeps everything else open, then
//! `(deny file-write*)` confines writes to the workspace, the run temp
//! directory, the known dependency caches, and device files, and `(deny
//! file-read*)` denies the home secret locations and the workspace credential
//! names. Read isolation is a deny list (decision 4 of #502): everything that is
//! not a credential stays readable, so a toolchain, git, and the system files
//! keep working. For an `--offline` run (#658) the profile also denies every
//! network operation except loopback TCP and unix sockets, so an arbitrary
//! program the lexical guard cannot name cannot reach the network.
//!
//! Terminal isolation (Issue #667): the write profile re-denies `/dev/tty*`
//! last, so a confined command cannot write to a terminal (its own or another
//! user's slave), and the same pattern is re-denied for reads, so it cannot
//! re-open the run's terminal by path and read the keys the user types; the
//! child's own session (a `setsid()` in `bounded_process`) has no controlling
//! terminal, so `TIOCSTI` is refused.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use super::{SandboxAvailability, SandboxPolicy, secret_locations};

const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";
const PROBE_PROFILE: &str = "(version 1)(allow default)";
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
/// A placeholder path for an absent cache so every profile parameter is always
/// defined. It matches nothing on a real system.
const UNSET_PATH: &str = "/commandagent-sandbox-unset";

/// The fixed write profile. `(allow default)` keeps everything else open;
/// `(deny file-write*)` then confines every write to the parameters below. The
/// read-deny rules are appended per run by [`profile`], because the number of
/// home secret locations is fixed but their names travel as parameters.
///
/// The device rule allows the whole `/dev` tree and then re-denies `/dev/tty*`
/// last (Seatbelt applies the last matching rule), so a confined command can
/// still use `/dev/null` and friends but cannot write to a terminal — its own or
/// another user's slave (`/dev/ttys*`) — see Issue #667.
///
/// The same `/dev/tty*` pattern is re-denied for reads. A confined command runs
/// in its own session with no controlling terminal, but it can still re-open the
/// run's terminal by path (`/dev/ttys*`) and read the keys the user types; the
/// read re-deny closes that path, while the already-open standard descriptors are
/// untouched. `/dev/null`, `/dev/urandom`, and the rest of `/dev` are unaffected,
/// and `/dev/ptmx` is still openable — but that does not give a usable pty: the
/// slave it would create (`/dev/ttys*`) is denied, so `openpty`, `script`,
/// `expect`, and `pexpect` cannot use a pty inside the isolation. That pty loss
/// is the cost of closing terminal reads and writes (Issue #667); allocating a
/// pty worked before #667.
const WRITE_PROFILE: &str = r#"
(version 1)
(allow default)
(deny file-write*)
(allow file-write* (subpath (param "WS")))
(allow file-write* (subpath (param "TMP")))
(allow file-write* (subpath (param "CACHE_CARGO_REGISTRY")))
(allow file-write* (subpath (param "CACHE_CARGO_GIT")))
(allow file-write* (subpath (param "CACHE_NPM")))
(allow file-write* (subpath (param "CACHE_PIP")))
(allow file-write* (subpath (param "CACHE_PLAYWRIGHT")))
(allow file-write* (literal (param "CACHE_CARGO_PACKAGE")))
(allow file-write* (regex #"^/dev/"))
(deny file-write* (regex #"^/dev/tty"))
(deny file-read* (regex #"^/dev/tty"))
"#;

/// The `--offline` network rules (Issue #658). `(deny network*)` blocks every
/// socket operation, then loopback TCP (in, out, and bind) and unix sockets
/// (outbound connect and bind) are re-allowed so local tools keep working. The
/// rules name no path and no address parameter — `localhost` is a Seatbelt
/// keyword, not a `-D` value — so they are a constant. Every operation is named
/// explicitly: a bare `(allow network* (local ip "localhost:*"))` would re-open
/// all outbound traffic, so the outbound rule uses `network-outbound` with a
/// remote filter.
const NETWORK_PROFILE: &str = r#"
(deny network*)
(allow network-outbound (remote ip "localhost:*"))
(allow network-outbound (remote unix-socket))
(allow network-inbound (local ip "localhost:*"))
(allow network-bind (local ip "localhost:*"))
(allow network-bind (local unix-socket))
"#;

/// The profile for a run, with `deny_count` home secret locations, the workspace
/// credential rules, and (for an `--offline` run) the network rules. Seatbelt
/// applies the last matching rule, so the template re-allow comes after the
/// workspace credential deny and keeps the three strict dotenv templates
/// readable. The network rules touch only `network*` operations, so their
/// position relative to the file rules does not matter.
fn profile(deny_count: usize, offline: bool) -> String {
    let mut profile = String::from(WRITE_PROFILE);
    for index in 0..deny_count {
        profile.push_str(&format!(
            "(deny file-read* (subpath (param \"RDENY_HOME_{index}\")))\n"
        ));
    }
    profile.push_str("(deny file-read* (regex (param \"RDENY_WS\")))\n");
    profile.push_str("(allow file-read* (regex (param \"RALLOW_WS_TEMPLATE\")))\n");
    // Re-deny a template below a secret-named directory, so the re-allow above
    // cannot open `.ssh/.env.example`.
    profile.push_str("(deny file-read* (regex (param \"RDENY_WS_TEMPLATE\")))\n");
    if offline {
        profile.push_str(NETWORK_PROFILE);
    }
    profile
}

/// Start `sandbox-exec` with a do-nothing profile. A nested sandbox reports
/// rc=71 (`Operation not permitted`), which is an honest "unavailable".
pub fn probe() -> SandboxAvailability {
    match run_probe() {
        Ok(output) => classify_probe_exit(
            output.success(),
            output.status.map(|status| status.to_string()),
        ),
        Err(err) => {
            SandboxAvailability::Unavailable(format!("sandbox probe could not start: {err}"))
        }
    }
}

fn run_probe() -> std::io::Result<crate::bounded_process::BoundedProcessOutput> {
    let mut command = Command::new(SANDBOX_EXEC);
    command
        .arg("-p")
        .arg(PROBE_PROFILE)
        .arg("true")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    crate::bounded_process::run_with_timeout(&mut command, PROBE_TIMEOUT)
}

/// Only a zero exit status means the backend can start. rc=71 (a nested
/// sandbox) and every other non-zero status are unavailable, with the status in
/// the reason; a missing status is still unavailable.
fn classify_probe_exit(success: bool, status: Option<String>) -> SandboxAvailability {
    if success {
        SandboxAvailability::Available
    } else {
        SandboxAvailability::Unavailable(format!(
            "sandbox probe exited with {}",
            status.unwrap_or_else(|| "no status".to_string())
        ))
    }
}

/// Rewrite `command` into `sandbox-exec -p <profile> -D ... <program> <args...>`.
///
/// The process's program, arguments, environment changes, and working directory
/// are transferred, and `TMPDIR` is set explicitly to the run temp directory.
/// Standard I/O is intentionally left unset: it does not survive the transfer,
/// so callers set it on the returned command.
pub fn wrap(command: Command, policy: &SandboxPolicy) -> Command {
    let home_secrets = secret_locations::home_secret_locations(&policy.home);
    let run_secrets = denied_run_secrets(policy);
    let mut wrapped = Command::new(SANDBOX_EXEC);
    wrapped
        .arg("-p")
        .arg(profile(home_secrets.len(), policy.offline) + &run_secret_rules(run_secrets.len()));
    define(&mut wrapped, "WS", Some(&policy.workspace_root));
    define(&mut wrapped, "TMP", Some(&policy.run_tmp_dir));
    define(
        &mut wrapped,
        "CACHE_CARGO_REGISTRY",
        policy.caches.cargo_registry.as_deref(),
    );
    define(
        &mut wrapped,
        "CACHE_CARGO_GIT",
        policy.caches.cargo_git.as_deref(),
    );
    define(&mut wrapped, "CACHE_NPM", policy.caches.npm.as_deref());
    define(&mut wrapped, "CACHE_PIP", policy.caches.pip.as_deref());
    define(
        &mut wrapped,
        "CACHE_PLAYWRIGHT",
        policy.caches.playwright.as_deref(),
    );
    define(
        &mut wrapped,
        "CACHE_CARGO_PACKAGE",
        policy.caches.cargo_package_cache.as_deref(),
    );

    for (index, location) in home_secrets.iter().enumerate() {
        define_text(
            &mut wrapped,
            &format!("RDENY_HOME_{index}"),
            &location.to_string_lossy(),
        );
    }
    for (index, location) in run_secrets.iter().enumerate() {
        define_text(
            &mut wrapped,
            &format!("RDENY_RUN_{index}"),
            &location.to_string_lossy(),
        );
    }
    define_text(
        &mut wrapped,
        "RDENY_WS",
        &secret_locations::workspace_credential_regex(&policy.workspace_root),
    );
    define_text(
        &mut wrapped,
        "RALLOW_WS_TEMPLATE",
        &secret_locations::workspace_template_regex(&policy.workspace_root),
    );
    define_text(
        &mut wrapped,
        "RDENY_WS_TEMPLATE",
        &secret_locations::workspace_template_under_secret_regex(&policy.workspace_root),
    );

    wrapped.arg(command.get_program());
    for arg in command.get_args() {
        wrapped.arg(arg);
    }
    for (key, value) in command.get_envs() {
        match value {
            Some(value) => {
                wrapped.env(key, value);
            }
            None => {
                wrapped.env_remove(key);
            }
        }
    }
    if let Some(dir) = command.get_current_dir() {
        wrapped.current_dir(dir);
    }
    wrapped.env("TMPDIR", &policy.run_tmp_dir);
    wrapped
}

/// The runtime secret folders this policy denies: none outside container scope.
fn denied_run_secrets(policy: &SandboxPolicy) -> Vec<PathBuf> {
    if policy.container_scope {
        secret_locations::run_secret_locations()
    } else {
        Vec::new()
    }
}

fn run_secret_rules(count: usize) -> String {
    (0..count)
        .map(|index| format!("(deny file-read* (subpath (param \"RDENY_RUN_{index}\")))\n"))
        .collect()
}

/// The container-scope profile: `(allow default)` with no workspace write
/// confinement, the same read denies as the full profile, and a write denial
/// for records/state, home secret locations, workspace credentials, and the
/// terminal. The exact run temp directory is re-allowed last.
fn container_profile(home_deny_count: usize, record_count: usize, offline: bool) -> String {
    let mut profile = String::from("(version 1)\n(allow default)\n");
    for index in 0..record_count {
        profile.push_str(&format!(
            "(deny file-write* (subpath (param \"RDENY_RECORD_{index}\")))\n"
        ));
    }
    for index in 0..home_deny_count {
        profile.push_str(&format!(
            "(deny file-write* (subpath (param \"RDENY_HOME_{index}\")))\n"
        ));
    }
    profile.push_str("(deny file-write* (regex (param \"RDENY_WS\")))\n");
    profile.push_str("(deny file-write* (regex #\"^/dev/tty\"))\n");
    profile.push_str("(deny file-read* (regex #\"^/dev/tty\"))\n");
    for index in 0..home_deny_count {
        profile.push_str(&format!(
            "(deny file-read* (subpath (param \"RDENY_HOME_{index}\")))\n"
        ));
    }
    profile.push_str("(deny file-read* (regex (param \"RDENY_WS\")))\n");
    profile.push_str("(allow file-read* (regex (param \"RALLOW_WS_TEMPLATE\")))\n");
    profile.push_str("(deny file-read* (regex (param \"RDENY_WS_TEMPLATE\")))\n");
    if offline {
        profile.push_str(NETWORK_PROFILE);
    }
    profile.push_str("(allow file-write* (subpath (param \"RDENY_RUN_TMP_ALLOW\")))\n");
    profile
}

/// Container-scope wrap: no workspace write confinement, protected write
/// denials kept, read denies and optional offline network rules unchanged.
pub fn wrap_container(
    command: Command,
    policy: &SandboxPolicy,
    protected_records: &[std::path::PathBuf],
) -> Command {
    let home_secrets = secret_locations::home_secret_locations(&policy.home);
    let run_secrets = denied_run_secrets(policy);
    let mut wrapped = Command::new(SANDBOX_EXEC);
    wrapped.arg("-p").arg(
        container_profile(home_secrets.len(), protected_records.len(), policy.offline)
            + &run_secret_rules(run_secrets.len()),
    );
    define(
        &mut wrapped,
        "RDENY_RUN_TMP_ALLOW",
        Some(&policy.run_tmp_dir),
    );
    for (index, location) in protected_records.iter().enumerate() {
        define(
            &mut wrapped,
            &format!("RDENY_RECORD_{index}"),
            Some(location),
        );
    }
    for (index, location) in home_secrets.iter().enumerate() {
        define_text(
            &mut wrapped,
            &format!("RDENY_HOME_{index}"),
            &location.to_string_lossy(),
        );
    }
    for (index, location) in run_secrets.iter().enumerate() {
        define_text(
            &mut wrapped,
            &format!("RDENY_RUN_{index}"),
            &location.to_string_lossy(),
        );
    }
    define_text(
        &mut wrapped,
        "RDENY_WS",
        &secret_locations::workspace_credential_regex(&policy.workspace_root),
    );
    define_text(
        &mut wrapped,
        "RALLOW_WS_TEMPLATE",
        &secret_locations::workspace_template_regex(&policy.workspace_root),
    );
    define_text(
        &mut wrapped,
        "RDENY_WS_TEMPLATE",
        &secret_locations::workspace_template_under_secret_regex(&policy.workspace_root),
    );
    wrapped.arg(command.get_program());
    for arg in command.get_args() {
        wrapped.arg(arg);
    }
    for (key, value) in command.get_envs() {
        match value {
            Some(value) => {
                wrapped.env(key, value);
            }
            None => {
                wrapped.env_remove(key);
            }
        }
    }
    if let Some(dir) = command.get_current_dir() {
        wrapped.current_dir(dir);
    }
    wrapped.env("TMPDIR", &policy.run_tmp_dir);
    wrapped
}

fn define(command: &mut Command, name: &str, path: Option<&Path>) {
    let value = path
        .map(canonical)
        .unwrap_or_else(|| UNSET_PATH.to_string());
    command.arg("-D").arg(format!("{name}={value}"));
}

/// Define a parameter whose value is already a literal string (a generated
/// regex), so it is not canonicalized as a path.
fn define_text(command: &mut Command, name: &str, value: &str) {
    command.arg("-D").arg(format!("{name}={value}"));
}

/// Resolve a path for a `-D` parameter. Not used for `RDENY_HOME_*`: Seatbelt
/// also matches the path as written, so the home deny list keeps both spellings.
fn canonical(path: &Path) -> String {
    secret_locations::resolve_nearest_existing(path)
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Issue #805: a `-D` path parameter is resolved by the same function as the
    /// secret locations, so a missing tail under a symlinked ancestor follows the
    /// link (the old copy kept the symlinked spelling), and an existing path is
    /// unchanged.
    #[cfg(unix)]
    #[test]
    fn canonical_resolves_a_missing_tail_like_the_secret_locations() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        std::fs::create_dir(base.join("real")).unwrap();
        std::os::unix::fs::symlink(base.join("real"), base.join("link")).unwrap();

        let missing = base.join("link/a/b");
        let expected = base.join("real/a/b");
        assert_eq!(canonical(&missing), expected.to_string_lossy());
        assert_eq!(
            canonical(&missing),
            secret_locations::resolve_nearest_existing(&missing).to_string_lossy()
        );
        assert_eq!(
            canonical(&base.join("link")),
            base.join("real").to_string_lossy()
        );
        assert_eq!(canonical(Path::new("relative/missing")), "relative/missing");
    }

    /// Issue #805: `RDENY_HOME_*` carries `home_secret_locations` verbatim, so the
    /// written and the resolved spelling of a secret under a symlinked ancestor
    /// both stay denied, without duplicates.
    #[cfg(unix)]
    #[test]
    fn rdeny_home_keeps_written_and_resolved_spellings_without_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let home = base.join("home");
        std::fs::create_dir_all(home.join(".config")).unwrap();
        std::fs::create_dir_all(base.join("real-cargo")).unwrap();
        std::fs::create_dir_all(base.join("outside")).unwrap();
        // ~/.ssh is dangling; ~/.cargo and ~/.config/gh point elsewhere.
        std::os::unix::fs::symlink(base.join("real/ssh"), home.join(".ssh")).unwrap();
        std::os::unix::fs::symlink(base.join("real-cargo"), home.join(".cargo")).unwrap();
        std::os::unix::fs::symlink(base.join("outside"), home.join(".config/gh")).unwrap();

        let policy = SandboxPolicy {
            workspace_root: base.join("ws"),
            run_tmp_dir: base.join("tmp"),
            caches: Default::default(),
            home: home.clone(),
            offline: false,
            dev_server_ports: Vec::new(),
            container_scope: false,
        };
        let wrapped = wrap(Command::new("true"), &policy);
        let args: Vec<String> = wrapped
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let values: Vec<&str> = args
            .iter()
            .filter_map(|arg| arg.strip_prefix("RDENY_HOME_"))
            .filter_map(|rest| rest.split_once('=').map(|(_, value)| value))
            .collect();

        for written in [
            home.join(".ssh"),
            home.join(".cargo/credentials"),
            home.join(".config/gh"),
        ] {
            let resolved = secret_locations::resolve_nearest_existing(&written);
            assert_ne!(written, resolved, "fixture must make the spellings differ");
            for spelling in [&written, &resolved] {
                let spelling = spelling.to_string_lossy();
                assert!(values.contains(&&*spelling), "{spelling} in {values:?}");
            }
        }
        let unique: std::collections::HashSet<&&str> = values.iter().collect();
        assert_eq!(
            unique.len(),
            values.len(),
            "duplicate RDENY_HOME value: {values:?}"
        );
    }

    #[test]
    fn profile_denies_each_home_location_and_re_allows_templates_last() {
        let built = profile(3, false);
        assert!(built.contains("(deny file-write*)"), "{built}");
        for index in 0..3 {
            assert!(
                built.contains(&format!(
                    "(deny file-read* (subpath (param \"RDENY_HOME_{index}\")))"
                )),
                "{built}"
            );
        }
        assert!(!built.contains("RDENY_HOME_3"), "{built}");
        let deny_ws = built
            .find("(deny file-read* (regex (param \"RDENY_WS\")))")
            .expect("workspace deny rule");
        let allow_template = built
            .find("(allow file-read* (regex (param \"RALLOW_WS_TEMPLATE\")))")
            .expect("template allow rule");
        let deny_template = built
            .find("(deny file-read* (regex (param \"RDENY_WS_TEMPLATE\")))")
            .expect("template re-deny rule");
        assert!(
            deny_ws < allow_template && allow_template < deny_template,
            "the template re-allow must sit between the deny and the re-deny: {built}"
        );
    }

    /// Issue #658: an offline profile denies every network operation and
    /// re-allows only loopback TCP and unix sockets; a non-offline profile adds
    /// no network rule, so the network is unchanged.
    #[test]
    fn profile_adds_network_confinement_only_when_offline() {
        let online = profile(0, false);
        assert!(!online.contains("network"), "{online}");

        let offline = profile(0, true);
        assert!(offline.contains("(deny network*)"), "{offline}");
        assert!(
            offline.contains("(allow network-outbound (remote ip \"localhost:*\"))"),
            "{offline}"
        );
        assert!(
            offline.contains("(allow network-outbound (remote unix-socket))"),
            "{offline}"
        );
        assert!(
            offline.contains("(allow network-bind (local unix-socket))"),
            "a unix socket must be bindable inside the isolation: {offline}"
        );
        // A bare `(allow network* (local ip …))` would re-open all outbound
        // traffic; every network rule must name its operation.
        assert!(!offline.contains("(allow network*"), "{offline}");
    }

    /// Issue #667: the device allow comes first and the terminal deny last, so
    /// Seatbelt's last-match rule closes `/dev/tty*` (including another
    /// terminal's `/dev/ttys*`) while `/dev/null` and friends stay writable.
    #[test]
    fn profile_denies_terminal_writes_after_allowing_devices() {
        let built = profile(0, false);
        let allow_devices = built
            .find("(allow file-write* (regex #\"^/dev/\"))")
            .expect("device allow rule");
        let deny_terminal = built
            .find("(deny file-write* (regex #\"^/dev/tty\"))")
            .expect("terminal deny rule");
        assert!(
            allow_devices < deny_terminal,
            "the terminal deny must come after the device allow: {built}"
        );
    }

    /// Issue #667: the same `/dev/tty*` pattern is re-denied for reads, after the
    /// `(allow default)`, so a confined command cannot re-open a terminal by path
    /// and read the keys the user types.
    #[test]
    fn profile_denies_terminal_reads() {
        let built = profile(0, false);
        let allow_default = built.find("(allow default)").expect("allow default rule");
        let deny_read = built
            .find("(deny file-read* (regex #\"^/dev/tty\"))")
            .expect("terminal read deny rule");
        assert!(
            allow_default < deny_read,
            "the terminal read deny must follow (allow default): {built}"
        );
    }

    #[test]
    fn probe_classifies_a_zero_exit_as_available() {
        assert_eq!(
            classify_probe_exit(true, Some("exit status: 0".to_string())),
            SandboxAvailability::Available
        );
    }

    #[test]
    fn probe_classifies_a_nested_exit_as_unavailable_with_the_status() {
        let result = classify_probe_exit(false, Some("exit status: 71".to_string()));
        match result {
            SandboxAvailability::Unavailable(reason) => {
                assert!(reason.contains("71"), "{reason}");
            }
            SandboxAvailability::Available => panic!("rc=71 must be unavailable"),
        }
    }

    #[test]
    fn probe_classifies_a_missing_status_as_unavailable() {
        assert!(matches!(
            classify_probe_exit(false, None),
            SandboxAvailability::Unavailable(_)
        ));
    }

    /// Both wrappers deny the runtime secret folders in container scope, whether
    /// or not they exist, and add no other rule.
    #[test]
    fn runtime_secret_folders_are_denied_only_in_container_scope() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let policy = SandboxPolicy::with_home(&base.join("ws"), &base.join("tmp"), base.join("h"));
        let scoped = policy.clone().with_container_scope(true);
        let args = |command: Command| -> Vec<String> {
            command
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect()
        };
        let pairs = [
            (
                args(wrap(Command::new("true"), &policy)),
                args(wrap(Command::new("true"), &scoped)),
            ),
            (
                args(wrap_container(Command::new("true"), &policy, &[])),
                args(wrap_container(Command::new("true"), &scoped, &[])),
            ),
        ];
        let locations = secret_locations::run_secret_locations();
        assert!(locations.contains(&PathBuf::from("/run/secrets")));
        assert!(locations.contains(&PathBuf::from("/var/run/secrets")));
        let resolved = secret_locations::resolve_nearest_existing(Path::new("/var/run/secrets"));
        assert!(locations.contains(&resolved));
        for (without, with) in pairs {
            assert!(!without.iter().any(|arg| arg.contains("RDENY_RUN_0")));
            let rules = run_secret_rules(locations.len());
            assert_eq!(rules.lines().count(), locations.len());
            assert_eq!(with[1], format!("{}{rules}", without[1]));
            for (index, location) in locations.iter().enumerate() {
                let value = format!("RDENY_RUN_{index}={}", location.display());
                assert!(with.contains(&value), "{value}");
            }
        }
    }

    #[test]
    fn default_profile_bytes_stay_unchanged() {
        let expected = format!(
            "{WRITE_PROFILE}(deny file-read* (regex (param \"RDENY_WS\")))\n(allow file-read* (regex (param \"RALLOW_WS_TEMPLATE\")))\n(deny file-read* (regex (param \"RDENY_WS_TEMPLATE\")))\n"
        );
        let built = profile(0, false);
        assert_eq!(built, expected);
        assert!(!built.contains("RDENY_RECORD"));
    }
}
