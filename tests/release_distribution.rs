#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

#[path = "support/exec_fixture.rs"]
mod exec_fixture;

const VERSION: &str = "1.2.3";
const TARGET: &str = "x86_64-apple-darwin";

struct InstallFixture {
    _temp: tempfile::TempDir,
    script: PathBuf,
    fake_bin: PathBuf,
    assets: PathBuf,
    home: PathBuf,
    temp_root: PathBuf,
    log: PathBuf,
}

impl InstallFixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let script = temp.path().join("install.sh");
        let fake_bin = temp.path().join("bin");
        let assets = temp.path().join("assets");
        let home = temp.path().join("home");
        let temp_root = temp.path().join("tmp");
        let log = temp.path().join("curl.log");

        fs::create_dir_all(&fake_bin).unwrap();
        fs::create_dir_all(&assets).unwrap();
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&temp_root).unwrap();
        exec_fixture::copy(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/install.sh"),
            &script,
        );
        write_executable(
            &fake_bin.join("uname"),
            r#"#!/bin/sh
case "${1-}" in
  -s) printf '%s\n' "$INSTALL_TEST_OS" ;;
  -m) printf '%s\n' "$INSTALL_TEST_ARCH" ;;
  *) exit 2 ;;
esac
"#,
        );
        write_executable(
            &fake_bin.join("curl"),
            r#"#!/bin/sh
output=""
url=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    -o)
      shift
      output=${1-}
      ;;
    -H)
      shift
      ;;
    -*) ;;
    *) url=$1 ;;
  esac
  shift
done
printf '%s\n' "$url" >> "$INSTALL_TEST_LOG"
case "$url" in
  */releases/latest)
    [ -n "$INSTALL_TEST_LATEST_TAG" ] || exit 22
    printf '{"tag_name":"%s"}\n' "$INSTALL_TEST_LATEST_TAG"
    ;;
  *"/releases?per_page="*)
    printf '%s\n' "$INSTALL_TEST_RELEASES_JSON"
    ;;
  */releases/download/*)
    [ -n "$output" ] || exit 2
    cp "$INSTALL_TEST_ASSETS/${url##*/}" "$output"
    ;;
  *) exit 22 ;;
esac
"#,
        );

        let fixture = Self {
            _temp: temp,
            script,
            fake_bin,
            assets,
            home,
            temp_root,
            log,
        };
        fixture.add_release(VERSION, TARGET);
        fixture
    }

    fn add_release(&self, version: &str, target: &str) {
        let payload = self.assets.join("payload");
        fs::create_dir_all(&payload).unwrap();
        write_executable(
            &payload.join("commandagent"),
            &format!("#!/bin/sh\nprintf 'commandagent {version} fixture\\n'\n"),
        );

        let archive_name = format!("commandagent-{version}-{target}.tar.gz");
        let archive = self.assets.join(&archive_name);
        let output = Command::new("tar")
            .args(["-czf"])
            .arg(&archive)
            .arg("commandagent")
            .current_dir(&payload)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", combined(&output));

        let hash = sha256(&archive);
        fs::write(
            self.assets.join(format!("{archive_name}.sha256")),
            format!("{hash}  {archive_name}\n"),
        )
        .unwrap();
    }

    fn run(&self, args: &[&str], os: &str, arch: &str) -> Output {
        self.run_with_releases(args, os, arch, &format!("v{VERSION}"), "[]")
    }

    fn run_with_releases(
        &self,
        args: &[&str],
        os: &str,
        arch: &str,
        latest_tag: &str,
        releases_json: &str,
    ) -> Output {
        self.run_with_releases_and_shell(args, os, arch, latest_tag, releases_json, None)
    }

    fn run_with_shell(&self, args: &[&str], os: &str, arch: &str, shell: &str) -> Output {
        self.run_with_releases_and_shell(args, os, arch, &format!("v{VERSION}"), "[]", Some(shell))
    }

    fn run_with_releases_and_shell(
        &self,
        args: &[&str],
        os: &str,
        arch: &str,
        latest_tag: &str,
        releases_json: &str,
        shell: Option<&str>,
    ) -> Output {
        let path = format!("{}:/usr/bin:/bin", self.fake_bin.display());
        let mut command = Command::new("/bin/sh");
        command
            .arg(&self.script)
            .args(args)
            .env("PATH", path)
            .env("HOME", &self.home)
            .env("TMPDIR", &self.temp_root)
            .env("INSTALL_TEST_ASSETS", &self.assets)
            .env("INSTALL_TEST_LOG", &self.log)
            .env("INSTALL_TEST_LATEST_TAG", latest_tag)
            .env("INSTALL_TEST_RELEASES_JSON", releases_json)
            .env("INSTALL_TEST_OS", os)
            .env("INSTALL_TEST_ARCH", arch)
            .env_remove("GITHUB_TOKEN");
        match shell {
            Some(shell) => {
                command.env("SHELL", shell);
            }
            None => {
                command.env_remove("SHELL");
            }
        }
        command.output().unwrap()
    }

    fn log_text(&self) -> String {
        fs::read_to_string(&self.log).unwrap_or_default()
    }
}

fn write_executable(path: &Path, contents: &str) {
    exec_fixture::stage(path, Some(contents), "755");
}

fn homebrew_formula_command() -> Command {
    let mut command = Command::new("/bin/sh");
    command
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/release/homebrew-formula.sh"))
        .env_remove("COMMANDAGENT_HOMEBREW_REPOSITORY");
    command
}

fn sha256(path: &Path) -> String {
    let output = Command::new("sha256sum").arg(path).output().or_else(|_| {
        Command::new("shasum")
            .args(["-a", "256"])
            .arg(path)
            .output()
    });
    let output = output.expect("sha256sum or shasum must be available for the test");
    assert!(output.status.success(), "{}", combined(&output));
    String::from_utf8(output.stdout)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .to_owned()
}

fn combined(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn latest_release_is_verified_and_installed_into_default_directory() {
    let fixture = InstallFixture::new();
    let output = fixture.run(&[], "Darwin", "x86_64");
    let text = combined(&output);
    let installed = fixture.home.join(".local/bin/commandagent");

    assert!(output.status.success(), "{text}");
    assert!(installed.is_file());
    assert_ne!(
        fs::metadata(&installed).unwrap().permissions().mode() & 0o111,
        0
    );
    assert!(text.contains("Verified SHA-256 checksum"), "{text}");
    assert!(text.contains("Add CommandAgent to PATH"), "{text}");
    assert!(text.contains("export PATH="), "{text}");
    assert!(fixture.log_text().contains("/releases/latest"));
    assert!(
        fixture
            .log_text()
            .contains("commandagent-1.2.3-x86_64-apple-darwin.tar.gz")
    );

    let installed_output = Command::new(installed).output().unwrap();
    assert!(installed_output.status.success());
    assert_eq!(
        String::from_utf8(installed_output.stdout).unwrap(),
        "commandagent 1.2.3 fixture\n"
    );
}

#[test]
fn newest_published_prerelease_is_installed_when_no_stable_release_exists() {
    let fixture = InstallFixture::new();
    fixture.add_release("1.3.0-rc.2", TARGET);
    // Compact JSON: a newer draft, then the newest published pre-release with
    // nested author/asset objects, then an older pre-release.
    let releases = concat!(
        r#"[{"tag_name":"v1.4.0-rc.1","body":"a, b","draft":true,"prerelease":true},"#,
        r#"{"author":{"login":"x","id":1},"tag_name":"v1.3.0-rc.2","draft":false,"#,
        r#""prerelease":true,"assets":[{"name":"a.tar.gz","size":1}]},"#,
        r#"{"tag_name":"v1.3.0-rc.1","draft":false,"prerelease":true}]"#,
    );

    let output = fixture.run_with_releases(&[], "Darwin", "x86_64", "", releases);
    let text = combined(&output);
    let installed = fixture.home.join(".local/bin/commandagent");

    assert!(output.status.success(), "{text}");
    assert!(
        text.contains("No stable release found; using pre-release v1.3.0-rc.2."),
        "{text}"
    );
    assert!(fixture.log_text().contains("/releases/latest"));
    assert!(fixture.log_text().contains("/releases?per_page=30"));
    assert!(
        fixture
            .log_text()
            .contains("commandagent-1.3.0-rc.2-x86_64-apple-darwin.tar.gz")
    );
    let installed_output = Command::new(installed).output().unwrap();
    assert_eq!(
        String::from_utf8(installed_output.stdout).unwrap(),
        "commandagent 1.3.0-rc.2 fixture\n"
    );
}

#[test]
fn missing_published_release_fails_without_installing_a_binary() {
    let fixture = InstallFixture::new();
    let drafts_only = r#"[{"tag_name":"v2.0.0","draft":true,"prerelease":false}]"#;

    for releases in ["[]", drafts_only] {
        let output = fixture.run_with_releases(&[], "Darwin", "x86_64", "", releases);
        let text = combined(&output);

        assert!(!output.status.success(), "{text}");
        assert!(
            text.contains("no published CommandAgent release was found"),
            "{text}"
        );
        assert!(!fixture.home.join(".local/bin/commandagent").exists());
        assert!(!fixture.log_text().contains("/releases/download/"));
    }
}

#[test]
fn explicit_version_and_prefix_skip_latest_release_lookup() {
    let fixture = InstallFixture::new();
    let prefix = fixture.home.join("tools");
    let prefix_arg = prefix.to_str().unwrap();
    let output = fixture.run(
        &["--version", "v1.2.3", "--prefix", prefix_arg],
        "Darwin",
        "amd64",
    );
    let text = combined(&output);

    assert!(output.status.success(), "{text}");
    assert!(prefix.join("commandagent").is_file());
    assert!(!fixture.log_text().contains("/releases/latest"));
}

#[test]
fn checksum_mismatch_fails_without_installing_a_binary() {
    let fixture = InstallFixture::new();
    let checksum = fixture
        .assets
        .join("commandagent-1.2.3-x86_64-apple-darwin.tar.gz.sha256");
    fs::write(checksum, format!("{}  archive.tar.gz\n", "0".repeat(64))).unwrap();

    let output = fixture.run(&["--version", VERSION], "Darwin", "x86_64");
    let text = combined(&output);

    assert!(!output.status.success(), "{text}");
    assert!(text.contains("checksum verification failed"), "{text}");
    assert!(!fixture.home.join(".local/bin/commandagent").exists());
}

#[test]
fn unsupported_platform_fails_before_downloading_assets() {
    let fixture = InstallFixture::new();
    let output = fixture.run(&["--version", VERSION], "Linux", "riscv64");
    let text = combined(&output);

    assert!(!output.status.success(), "{text}");
    assert!(
        text.contains("unsupported operating system or architecture: Linux/riscv64"),
        "{text}"
    );
    assert!(fixture.log_text().is_empty());
}

#[test]
fn linux_aarch64_resolves_to_the_musl_release_and_verifies_the_checksum() {
    let fixture = InstallFixture::new();
    fixture.add_release(VERSION, "aarch64-unknown-linux-musl");

    for arch in ["aarch64", "arm64"] {
        let prefix = fixture.home.join(format!("aarch64-{arch}"));
        let prefix_arg = prefix.to_str().unwrap();
        let output = fixture.run(
            &["--version", VERSION, "--prefix", prefix_arg],
            "Linux",
            arch,
        );
        let text = combined(&output);

        assert!(output.status.success(), "{arch}: {text}");
        assert!(
            text.contains("for aarch64-unknown-linux-musl"),
            "{arch}: {text}"
        );
        assert!(text.contains("Verified SHA-256 checksum"), "{arch}: {text}");
        assert!(
            fixture
                .log_text()
                .contains("commandagent-1.2.3-aarch64-unknown-linux-musl.tar.gz"),
            "{arch}: {}",
            fixture.log_text()
        );
        let installed = prefix.join("commandagent");
        assert!(installed.is_file(), "{arch}: {text}");
        let installed_output = Command::new(&installed).output().unwrap();
        assert!(installed_output.status.success(), "{arch}");
    }
}

#[test]
fn release_workflow_preserves_the_distribution_contract() {
    let workflow = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join(".github/workflows/release.yml"),
    )
    .unwrap();

    for required in [
        "tags:\n      - \"v*\"",
        "actions/checkout@v7",
        "actions/upload-artifact@v7",
        "actions/download-artifact@v8",
        "softprops/action-gh-release@v3",
        "cargo test --locked",
        // The Linux strict isolation tests (#982) need user namespaces and fail when this is
        // unset, so the release test job prepares the runner and says what it must answer.
        "sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0",
        "COMMANDAGENT_TEST_LINUX_STRICT: available",
        "needs: [test, pty]",
        "bash scripts/ci-pty.sh",
        "aarch64-apple-darwin",
        "x86_64-apple-darwin",
        "runner: macos-15-intel",
        "x86_64-unknown-linux-gnu",
        "x86_64-unknown-linux-musl",
        "aarch64-unknown-linux-musl",
        "runner: ubuntu-24.04-arm",
        "      - if: endsWith(matrix.target, '-linux-musl')\n        run: sudo apt-get update && sudo apt-get install --yes musl-tools",
        "      - run: cargo build --release --locked --target ${{ matrix.target }}\n        env:\n          CC_aarch64_unknown_linux_musl: musl-gcc",
        "cargo build --release --locked --target",
        "commandagent-${version}-${{ matrix.target }}.tar.gz",
        "shasum -a 256 -c",
        "sha256sum \"$archive\"",
        "sha256sum -c",
        "generate_release_notes: true",
        "prerelease: ${{ contains(github.ref_name, '-') }}",
    ] {
        assert!(
            workflow.contains(required),
            "missing workflow contract: {required}"
        );
    }

    for obsolete in [
        "runner: macos-13",
        "generate-notes:",
        "actions/checkout@v4",
        "actions/upload-artifact@v4",
        "actions/download-artifact@v4",
        "softprops/action-gh-release@v2",
    ] {
        assert!(
            !workflow.contains(obsolete),
            "obsolete workflow configuration remains: {obsolete}"
        );
    }
}

#[test]
fn path_guidance_is_shell_specific_and_leaves_rc_files_untouched() {
    let cases = [
        ("/bin/zsh", ".zshrc", "~/.zshrc", false),
        ("/bin/bash", ".bashrc", "~/.bashrc", false),
        (
            "/usr/local/bin/fish",
            ".config/fish/config.fish",
            "~/.config/fish/config.fish",
            true,
        ),
        ("/bin/sh", ".profile", "~/.profile", false),
    ];

    for (shell, rc_relative, rc_display, fish) in cases {
        let fixture = InstallFixture::new();
        let prefix = fixture.home.join("guidance-bin");
        let prefix_arg = prefix.to_str().unwrap();
        let rc_path = fixture.home.join(rc_relative);
        fs::create_dir_all(rc_path.parent().unwrap()).unwrap();
        let sentinel = "# sentinel: installer must not modify this file\n";
        fs::write(&rc_path, sentinel).unwrap();

        let output = fixture.run_with_shell(
            &["--version", VERSION, "--prefix", prefix_arg],
            "Darwin",
            "x86_64",
            shell,
        );
        let text = combined(&output);

        assert!(output.status.success(), "{shell}: {text}");
        assert!(text.contains("Add CommandAgent to PATH"), "{shell}: {text}");
        assert!(text.contains(rc_display), "{shell}: {text}");
        let expected_command = if fish {
            format!("fish_add_path \"{prefix_arg}\"")
        } else {
            format!("export PATH=\"{prefix_arg}:$PATH\"")
        };
        assert!(text.contains(&expected_command), "{shell}: {text}");
        assert!(
            text.contains(&format!("  {expected_command}\n")),
            "{shell}: {text}"
        );
        assert_eq!(
            fs::read_to_string(&rc_path).unwrap(),
            sentinel,
            "{shell}: installer must not modify {rc_display}"
        );
    }
}

#[test]
fn homebrew_formula_dry_run_lists_all_targets_and_version() {
    let sha_arm = "a".repeat(64);
    let sha_intel = "b".repeat(64);
    let sha_linux = "c".repeat(64);
    let sha_linux_aarch64 = "d".repeat(64);
    let output = homebrew_formula_command()
        .args([
            "--version",
            "v1.2.3",
            "--aarch64-apple-darwin",
            sha_arm.as_str(),
            "--x86_64-apple-darwin",
            sha_intel.as_str(),
            "--x86_64-unknown-linux-musl",
            sha_linux.as_str(),
            "--aarch64-unknown-linux-musl",
            sha_linux_aarch64.as_str(),
        ])
        .output()
        .unwrap();
    let text = combined(&output);

    assert!(output.status.success(), "{text}");
    for expected in [
        "class Commandagent < Formula",
        "homepage \"https://github.com/Kewton/CommandAgent\"",
        "version \"1.2.3\"",
        "https://github.com/Kewton/CommandAgent/releases/download/v1.2.3/",
        "commandagent-1.2.3-aarch64-apple-darwin.tar.gz",
        "commandagent-1.2.3-x86_64-apple-darwin.tar.gz",
        "commandagent-1.2.3-x86_64-unknown-linux-musl.tar.gz",
        "commandagent-1.2.3-aarch64-unknown-linux-musl.tar.gz",
        sha_arm.as_str(),
        sha_intel.as_str(),
        sha_linux.as_str(),
        sha_linux_aarch64.as_str(),
    ] {
        assert!(text.contains(expected), "missing {expected}: {text}");
    }
    let linux_arm_block = format!(
        "on_linux do\n    on_arm do\n      url \"https://github.com/Kewton/CommandAgent/releases/download/v1.2.3/commandagent-1.2.3-aarch64-unknown-linux-musl.tar.gz\"\n      sha256 \"{sha_linux_aarch64}\"\n    end\n    on_intel do"
    );
    assert!(
        text.contains(&linux_arm_block),
        "missing Linux arm block: {text}"
    );
}

#[test]
fn homebrew_formula_can_be_written_to_a_file() {
    let temp = tempfile::tempdir().unwrap();
    let formula_path = temp.path().join("commandagent.rb");
    let sha_arm = "d".repeat(64);
    let sha_intel = "e".repeat(64);
    let sha_linux = "f".repeat(64);
    let sha_linux_aarch64 = "9".repeat(64);
    let output = homebrew_formula_command()
        .args([
            "--version",
            "1.2.3",
            "--aarch64-apple-darwin",
            sha_arm.as_str(),
            "--x86_64-apple-darwin",
            sha_intel.as_str(),
            "--x86_64-unknown-linux-musl",
            sha_linux.as_str(),
            "--aarch64-unknown-linux-musl",
            sha_linux_aarch64.as_str(),
            "--output",
            formula_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();

    assert!(output.status.success(), "{}", combined(&output));
    let text = fs::read_to_string(&formula_path).unwrap();
    assert!(text.contains("class Commandagent < Formula"), "{text}");
    assert!(text.contains("version \"1.2.3\""), "{text}");
    assert!(
        text.contains("commandagent-1.2.3-aarch64-apple-darwin.tar.gz"),
        "{text}"
    );
}

#[test]
fn homebrew_formula_rejects_invalid_version_and_checksum() {
    let sha_arm = "a".repeat(64);
    let sha_intel = "b".repeat(64);
    let sha_linux = "c".repeat(64);
    let sha_linux_aarch64 = "d".repeat(64);
    let output = homebrew_formula_command()
        .args([
            "--version",
            "bad version",
            "--aarch64-apple-darwin",
            sha_arm.as_str(),
            "--x86_64-apple-darwin",
            sha_intel.as_str(),
            "--x86_64-unknown-linux-musl",
            sha_linux.as_str(),
            "--aarch64-unknown-linux-musl",
            sha_linux_aarch64.as_str(),
        ])
        .output()
        .unwrap();
    let text = combined(&output);

    assert!(!output.status.success(), "{text}");
    assert!(text.contains("invalid release version"), "{text}");

    let short = "a".repeat(63);
    let output = homebrew_formula_command()
        .args([
            "--version",
            "1.2.3",
            "--aarch64-apple-darwin",
            short.as_str(),
            "--x86_64-apple-darwin",
            sha_intel.as_str(),
            "--x86_64-unknown-linux-musl",
            sha_linux.as_str(),
            "--aarch64-unknown-linux-musl",
            sha_linux_aarch64.as_str(),
        ])
        .output()
        .unwrap();
    let text = combined(&output);

    assert!(!output.status.success(), "{text}");
    assert!(
        text.contains("aarch64-apple-darwin checksum must be 64 hexadecimal characters"),
        "{text}"
    );

    let output = homebrew_formula_command()
        .args([
            "--version",
            "1.2.3",
            "--aarch64-apple-darwin",
            sha_arm.as_str(),
            "--x86_64-apple-darwin",
            sha_intel.as_str(),
            "--x86_64-unknown-linux-musl",
            sha_linux.as_str(),
            "--aarch64-unknown-linux-musl",
            short.as_str(),
        ])
        .output()
        .unwrap();
    let text = combined(&output);

    assert!(!output.status.success(), "{text}");
    assert!(
        text.contains("aarch64-unknown-linux-musl checksum must be 64 hexadecimal characters"),
        "{text}"
    );

    let output = homebrew_formula_command()
        .args([
            "--version",
            "1.2.3",
            "--aarch64-apple-darwin",
            sha_arm.as_str(),
            "--x86_64-apple-darwin",
            sha_intel.as_str(),
            "--x86_64-unknown-linux-musl",
            sha_linux.as_str(),
        ])
        .output()
        .unwrap();
    let text = combined(&output);

    assert!(!output.status.success(), "{text}");
    assert!(
        text.contains("aarch64-unknown-linux-musl checksum must not be empty"),
        "{text}"
    );
}

#[test]
fn homebrew_formula_homepage_follows_repository_override() {
    let sha_arm = "a".repeat(64);
    let sha_intel = "b".repeat(64);
    let sha_linux = "c".repeat(64);
    let sha_linux_aarch64 = "d".repeat(64);
    let output = homebrew_formula_command()
        .env("COMMANDAGENT_HOMEBREW_REPOSITORY", "Example/Repo")
        .args([
            "--version",
            "1.2.3",
            "--aarch64-apple-darwin",
            sha_arm.as_str(),
            "--x86_64-apple-darwin",
            sha_intel.as_str(),
            "--x86_64-unknown-linux-musl",
            sha_linux.as_str(),
            "--aarch64-unknown-linux-musl",
            sha_linux_aarch64.as_str(),
        ])
        .output()
        .unwrap();
    let text = combined(&output);

    assert!(output.status.success(), "{text}");
    assert!(
        text.contains("homepage \"https://github.com/Example/Repo\""),
        "{text}"
    );
    assert!(
        text.contains("https://github.com/Example/Repo/releases/download/v1.2.3/"),
        "{text}"
    );
}

#[test]
fn release_workflow_wires_homebrew_formula_generation_without_tap_push() {
    let workflow = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join(".github/workflows/release.yml"),
    )
    .unwrap();

    for required in [
        "scripts/release/homebrew-formula.sh",
        "--output commandagent.rb",
        "name: homebrew-formula",
        "path: commandagent.rb",
        "sha_for aarch64-apple-darwin",
        "sha_for x86_64-apple-darwin",
        "sha_for x86_64-unknown-linux-musl",
        "sha_for aarch64-unknown-linux-musl",
        "--aarch64-unknown-linux-musl",
        "Kewton/homebrew-tap",
        "maintainer",
    ] {
        assert!(
            workflow.contains(required),
            "missing Homebrew formula wiring: {required}"
        );
    }

    for forbidden in ["git push", "HOMEBREW_TAP_TOKEN", "cargo publish"] {
        assert!(
            !workflow.contains(forbidden),
            "the workflow must not push to the tap or publish a crate: {forbidden}"
        );
    }
}

#[test]
fn cargo_package_include_covers_production_assets_outside_src() {
    let manifest =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml")).unwrap();
    for entry in [
        "/intents/**",
        "/gui/public/commandagent-gui-contract.json",
        "/workspace/management/bench/community/synthetic-community/schema/app-spec.schema.yaml",
        "/workspace/management/bench/community/appspec-schema/positive/computed-chain/app.spec.yaml",
    ] {
        assert!(manifest.contains(entry), "missing include entry: {entry}");
    }
    for path in [
        "intents/investigate.yaml",
        "intents/fix.yaml",
        "intents/create.yaml",
        "gui/public/commandagent-gui-contract.json",
    ] {
        assert!(
            Path::new(env!("CARGO_MANIFEST_DIR")).join(path).is_file(),
            "missing packaged asset: {path}"
        );
    }
    // This branch and the two old Cargo.toml lines are removed together in Phase 3.
    let workspace_management = Path::new(env!("CARGO_MANIFEST_DIR")).join("workspace/management");
    if workspace_management.is_dir() {
        for path in [
            "workspace/management/bench/community/synthetic-community/schema/app-spec.schema.yaml",
            "workspace/management/bench/community/appspec-schema/positive/computed-chain/app.spec.yaml",
        ] {
            assert!(
                Path::new(env!("CARGO_MANIFEST_DIR")).join(path).is_file(),
                "missing packaged legacy asset: {path}"
            );
        }
    }
    for path in [
        "src/planner/profiles/community_mini_app/assets/app-spec.schema.yaml",
        "src/planner/profiles/community_mini_app/assets/computed-chain-app.spec.yaml",
    ] {
        assert!(
            Path::new(env!("CARGO_MANIFEST_DIR")).join(path).is_file(),
            "missing packaged asset: {path}"
        );
    }
    let production = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/planner/profiles/community_mini_app.rs"),
    )
    .unwrap();
    for include in [
        "include_str!(\"community_mini_app/assets/app-spec.schema.yaml\")",
        "include_str!(\"community_mini_app/assets/computed-chain-app.spec.yaml\")",
    ] {
        assert!(
            production.contains(include),
            "production community_mini_app.rs does not include {include}"
        );
    }
}
