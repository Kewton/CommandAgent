use std::path::Path;
use std::process::Command;

use tempfile::TempDir;

fn scratch_tempdir() -> TempDir {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/scratch/container-sandbox-tests");
    std::fs::create_dir_all(&base).unwrap();
    tempfile::Builder::new()
        .prefix("sandbox-")
        .tempdir_in(&base)
        .unwrap()
}

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_commandagent")
}

#[test]
fn container_help_is_reachable_and_states_stage_one_limits() {
    let output = Command::new(binary())
        .arg("--help")
        .output()
        .expect("run commandagent --help");
    assert!(output.status.success());
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(help.contains("--workspace-scope"));
    assert!(help.contains("Relax the workspace path checks of Bash, Read, Write, and Edit"));
    assert!(
        help.contains(
            "verification commands keep write confinement when the OS sandbox is applied"
        )
    );
    assert!(help.contains(
        "Proxy and package-index variables (http_proxy, https_proxy, no_proxy, their upper-case forms, PIP_*, UV_*) are passed to child commands; with --offline the proxy variables are not."
    ));
    assert!(help.contains(
        "On Linux a program started from Bash such as Python can rewrite record and state files outside the workspace"
    ));
    assert!(help.contains("Refused with --sandbox required, COMMANDAGENT_RUN_BUDGET, or a state dir equal to or above the workspace."));
}

#[test]
fn workspace_scope_cli_parsing_accepts_only_container() {
    use clap::Parser;
    use commandagent::cli::Cli;
    use commandagent::tools::workspace_scope::WorkspaceScopeArg;

    let cli = Cli::try_parse_from([
        "commandagent",
        "--workspace-scope",
        "container",
        "--prompt",
        "hello",
    ])
    .unwrap();
    assert_eq!(cli.workspace_scope, Some(WorkspaceScopeArg::Container));

    let default_cli = Cli::try_parse_from(["commandagent", "--prompt", "hello"]).unwrap();
    assert_eq!(default_cli.workspace_scope, None);

    assert!(Cli::try_parse_from(["commandagent", "--workspace-scope", "workspace"]).is_err());
}

fn run_refusal(
    args: &[&str],
    envs: &[(&str, &str)],
    workspace: &Path,
    state: &Path,
) -> (i32, String, TempDir) {
    let temp = scratch_tempdir();
    let home = temp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let mut command = Command::new(binary());
    command
        .arg("--prompt")
        .arg("hello")
        .arg("--provider")
        .arg("ollama");
    for arg in args {
        command.arg(arg);
    }
    command
        .arg("--cwd")
        .arg(workspace)
        .arg("--state-dir")
        .arg(state);
    command.env("HOME", &home);
    command.env("XDG_STATE_HOME", temp.path().join("xdg"));
    for (key, value) in envs {
        command.env(key, value);
    }
    let output = command.output().expect("run commandagent");
    let code = output.status.code().unwrap_or(-1);
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    (code, stderr, temp)
}

#[test]
fn sandbox_required_and_run_budget_refuse_before_creating_state() {
    let temp = scratch_tempdir();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let state = temp.path().join("state").join("commandagent");
    let (code, stderr, _keep) = run_refusal(
        &["--workspace-scope", "container", "--sandbox", "required"],
        &[],
        &workspace,
        &state,
    );
    assert_eq!(code, 2, "{stderr}");
    assert!(stderr.contains("--sandbox required"), "{stderr}");
    assert!(!state.exists());
    assert!(!workspace.join(".commandagent").exists());

    let state2 = temp.path().join("state2").join("commandagent");
    let (code, stderr, _keep) = run_refusal(
        &["--workspace-scope", "container"],
        &[("COMMANDAGENT_RUN_BUDGET", "1")],
        &workspace,
        &state2,
    );
    assert_eq!(code, 2, "{stderr}");
    assert!(stderr.contains("COMMANDAGENT_RUN_BUDGET"), "{stderr}");
    assert!(!state2.exists());
}

#[test]
fn state_dir_same_as_or_above_workspace_is_refused() {
    let temp = scratch_tempdir();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let state_above = temp.path().to_path_buf();
    let (code, stderr, _keep) = run_refusal(
        &["--workspace-scope", "container", "--sandbox", "off"],
        &[],
        &workspace,
        &state_above,
    );
    assert_eq!(code, 2, "{stderr}");
    assert!(stderr.contains("state dir"), "{stderr}");
    assert!(!workspace.join(".commandagent").exists());
    assert!(!state_above.join("events.jsonl").exists());
}

#[cfg(target_os = "macos")]
#[test]
fn seatbelt_container_profile_drops_workspace_write_confinement_and_keeps_record_denial() {
    use commandagent::tools::os_sandbox::SandboxPolicy;
    use commandagent::tools::os_sandbox::seatbelt;

    let temp = scratch_tempdir();
    let workspace = temp.path().join("workspace");
    let run_tmp = temp.path().join("state/sandbox/run-1");
    let home = temp.path().join("home");
    let record = temp.path().join("state/commandagent");
    for path in [&workspace, &run_tmp, &home, &record] {
        std::fs::create_dir_all(path).unwrap();
    }
    let policy = SandboxPolicy::with_home(&workspace, &run_tmp, home.clone());
    let protected = vec![record.clone(), workspace.join(".commandagent")];
    let command = seatbelt::wrap_container(Command::new("true"), &policy, &protected);
    let args: Vec<String> = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let profile = &args[1];
    assert!(profile.contains("(allow default)"));
    assert!(!profile.contains("(allow file-write* (subpath (param \"WS\")))"));
    assert!(profile.contains("(deny file-write* (subpath (param \"RDENY_RECORD_0\")))"));
    assert!(profile.contains("(deny file-write* (subpath (param \"RDENY_RECORD_1\")))"));
    assert!(profile.contains("(deny file-read* (regex (param \"RDENY_WS\")))"));
    let last_line = profile.lines().rev().find(|line| !line.is_empty()).unwrap();
    assert_eq!(
        last_line,
        "(allow file-write* (subpath (param \"RDENY_RUN_TMP_ALLOW\")))"
    );
    assert!(args.iter().any(|arg| arg.starts_with("RDENY_RECORD_0=")));
    assert!(
        args.iter()
            .any(|arg| arg.starts_with("RDENY_RUN_TMP_ALLOW="))
    );
}

#[cfg(target_os = "linux")]
mod linux_kernel {
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::{Mutex, MutexGuard};
    use std::time::Duration;

    use commandagent::bounded_process;
    use commandagent::tools::os_sandbox::{
        self, SandboxAvailability, SandboxMode, SandboxPolicy, landlock,
    };
    use commandagent::tools::workspace_scope;
    use tempfile::TempDir;

    static LOCK: Mutex<()> = Mutex::new(());

    fn lock() -> MutexGuard<'static, ()> {
        LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn quote(path: &Path) -> String {
        format!("'{}'", path.display().to_string().replace('\'', "'\\''"))
    }

    struct Fixture {
        _temp: TempDir,
        root: PathBuf,
        home: PathBuf,
        outside: PathBuf,
        outside_a: PathBuf,
        outside_b: PathBuf,
        _scope: workspace_scope::ScopeGuard,
    }

    fn fixture() -> Fixture {
        let temp = super::scratch_tempdir();
        let base = temp.path();
        let root = base.join("ws");
        let home = base.join("home");
        let state = base.join("state");
        let spill = base.join("spill");
        let run_tmp = state.join("sandbox/run-1");
        let outside = base.join("outside");
        let outside_a = outside.join("a");
        let outside_b = outside.join("b");
        for dir in [
            &root,
            &home.join(".ssh"),
            &state,
            &spill,
            &run_tmp,
            &outside_a,
            &outside_b,
        ] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let scope = workspace_scope::install_for_test(true, &root, &home, &state, None, &spill);
        os_sandbox::install_for_test(
            SandboxMode::Auto,
            SandboxPolicy::with_home(&root, &run_tmp, home.clone()),
            SandboxAvailability::Available,
        );
        assert!(
            landlock::detected_abi() > 0,
            "Landlock must be available on this Linux runner"
        );
        Fixture {
            _temp: temp,
            root,
            home,
            outside,
            outside_a,
            outside_b,
            _scope: scope,
        }
    }

    fn run_container(root: &Path, command: &str) -> (bool, String, String) {
        let mut process = Command::new("sh");
        process.arg("-c").arg(command).current_dir(root);
        let mut process = os_sandbox::wrap_command_container(process).expect("container wrap");
        process.stdout(Stdio::piped()).stderr(Stdio::piped());
        let output = bounded_process::run_with_timeout(&mut process, Duration::from_secs(60))
            .expect("spawn wrapped command");
        (
            output.success(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    }

    #[test]
    fn container_ruleset_allows_tmp_workspace_and_home_limits() {
        let _lock = lock();
        let fixture = fixture();
        let tmp = std::env::temp_dir().join(format!(
            "commandagent-container-scope-{}-{}.txt",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let tmp_cmd = format!("echo tmpx > {} && cat {}", quote(&tmp), quote(&tmp));
        let (ok, stdout, stderr) = run_container(&fixture.root, &tmp_cmd);
        let _ = std::fs::remove_file(&tmp);
        assert!(ok, "new file in /tmp must work: {stderr}");
        assert_eq!(stdout.trim(), "tmpx");

        let workspace_file = fixture.root.join("direct.txt");
        let workspace_cmd = format!(
            "echo workx > {} && cat {}",
            quote(&workspace_file),
            quote(&workspace_file)
        );
        let (ok, stdout, stderr) = run_container(&fixture.root, &workspace_cmd);
        assert!(ok, "workspace direct new file must work: {stderr}");
        assert_eq!(stdout.trim(), "workx");

        let fresh = fixture.home.join("fresh.txt");
        let fresh_cmd = format!("echo homex > {} && cat {}", quote(&fresh), quote(&fresh));
        let (ok, _, _) = run_container(&fixture.root, &fresh_cmd);
        assert!(!ok, "same-command fresh file under HOME must be unreadable");
        let (ok, stdout, stderr) = run_container(&fixture.root, &format!("cat {}", quote(&fresh)));
        assert!(ok, "next command must read the HOME file: {stderr}");
        assert_eq!(stdout.trim(), "homex");
    }

    #[test]
    fn container_ruleset_allows_cross_folder_links_and_renames_per_abi() {
        let _lock = lock();
        let fixture = fixture();
        let abi = landlock::detected_abi();
        let workspace_a = fixture.root.join("wa");
        let workspace_b = fixture.root.join("wb");
        std::fs::create_dir_all(&workspace_a).unwrap();
        std::fs::create_dir_all(&workspace_b).unwrap();
        std::fs::write(workspace_a.join("f"), "inside\n").unwrap();
        let inside = format!(
            "ln {} {} && mv {} {}",
            quote(&workspace_a.join("f")),
            quote(&workspace_b.join("g")),
            quote(&workspace_b.join("g")),
            quote(&workspace_b.join("h")),
        );
        let (inside_ok, _, inside_err) = run_container(&fixture.root, &inside);
        std::fs::write(fixture.outside_a.join("f"), "outside\n").unwrap();
        let outside = format!(
            "ln {} {} && mv {} {}",
            quote(&fixture.outside_a.join("f")),
            quote(&fixture.outside_b.join("g")),
            quote(&fixture.outside_b.join("g")),
            quote(&fixture.outside_b.join("h")),
        );
        let (outside_ok, _, outside_err) = run_container(&fixture.root, &outside);
        if abi >= 2 {
            assert!(
                inside_ok,
                "inside ln/rename must work on ABI {abi}: {inside_err}"
            );
            assert!(
                outside_ok,
                "outside ln/rename must work on ABI {abi}: {outside_err}"
            );
        } else {
            assert!(!inside_ok, "ABI 1 cannot allow Refer: {inside_err}");
            assert!(!outside_ok, "ABI 1 cannot allow Refer: {outside_err}");
        }

        let credential = fixture.home.join(".ssh/secret");
        std::fs::write(&credential, "fake-canary\n").unwrap();
        let moved = fixture.outside.join("moved");
        let rename = format!("mv {} {}", quote(&credential), quote(&moved));
        let (ok, _, stderr) = run_container(&fixture.root, &rename);
        assert!(
            !ok,
            "move from a credential folder outward must fail: {stderr}"
        );
        assert!(!moved.exists());
    }
}
