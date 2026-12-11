#![cfg(unix)]

//! Issue #1332: a `Grep` or `Glob` walk must not expose a hidden or
//! outside-workspace target through a symlink whose own name is ordinary.
//!
//! The walkers visit lexical paths. `src/foo -> ../.git` has no hidden
//! component, so the component check passed and `Grep` recursed into `.git`;
//! `src/cfg -> ../.git/config` was read as an ordinary file, and `Glob`
//! listed the link's name. The fix resolves the link and asks the same
//! workspace policy the direct tools use.
//!
//! Choices pinned here:
//!
//! - a directory or file symlink whose resolved location is hidden
//!   (`.git`, `.commandagent`, `.anvil`, an untracked build directory) is
//!   skipped by both walkers and by a `Read` directory listing;
//! - a link that resolves outside the workspace, or cannot be resolved at
//!   all (a broken link), is skipped (fail-closed);
//! - an ordinary symlink to ordinary workspace source keeps its behavior:
//!   `Grep` follows directory and file links, `Glob` lists a file link by name
//!   and, because it never follows directory links, lists nothing below one,
//!   and a `Read` listing names a directory link with its trailing `/`.
//!
//! Every workspace is a disposable temporary directory; no provider is
//! reached and no `Bash` tool runs.

use std::path::{Path, PathBuf};

use commandagent::mode::ExecutionMode;
use commandagent::tools::glob;
use commandagent::tools::grep;
use commandagent::tools::registry::{ToolContext, ToolRegistry};
use commandagent::tools::workspace_policy::WorkspacePolicy;
use serde_json::json;

const SECRET: &str = "issue1332_hidden_secret_marker";
const PUBLIC: &str = "issue1332_public_marker";

/// `(link target relative to `src/`, hidden file that holds `SECRET`)`.
const HIDDEN_DIRECTORIES: [(&str, &str); 4] = [
    ("../.git", ".git/config"),
    ("../.commandagent", ".commandagent/state.json"),
    ("../.anvil", ".anvil/plan.yaml"),
    ("../target", "target/secret.txt"),
];

/// `(link target relative to `src/`, hidden file that holds `SECRET`)`.
const HIDDEN_FILES: [(&str, &str); 4] = [
    ("../.git/config", ".git/config"),
    ("../.commandagent/state.json", ".commandagent/state.json"),
    ("../.anvil/plan.yaml", ".anvil/plan.yaml"),
    ("../target/secret.txt", "target/secret.txt"),
];

fn grep_tool(root: &Path, pattern: &str) -> String {
    grep::run(root, pattern, None, false, WorkspacePolicy::NormalTask).unwrap()
}

fn glob_tool(root: &Path, pattern: &str) -> String {
    glob::run(root, pattern, WorkspacePolicy::NormalTask).unwrap()
}

fn read_tool(root: &Path, path: &str) -> String {
    let context = ToolContext {
        root: root.to_path_buf(),
        mode: ExecutionMode::Act,
        auto_approve: true,
        interactive_approval: false,
        offline: false,
        workspace_policy: WorkspacePolicy::NormalTask,
        eval_events_path: None,
        expected_paths: Vec::new(),
        protected_paths: Vec::new(),
    };
    ToolRegistry::default()
        .execute("Read", &json!({ "path": path }), &context)
        .unwrap()
}

fn write(root: &Path, relative: &str, content: &str) -> PathBuf {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, content).unwrap();
    path
}

fn symlink(target: impl AsRef<Path>, link: &Path) {
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(target, link).unwrap();
}

fn secret_content() -> String {
    format!("{SECRET}\n")
}

fn assert_no_secret(output: &str, context: &str) {
    assert!(!output.contains(SECRET), "{context}: {output}");
}

/// Acceptance 1 (directory symlink): `Grep` must not recurse into a hidden
/// target reached through an ordinary-named directory link, and the walk still
/// finds ordinary files.
#[test]
fn grep_does_not_follow_a_directory_symlink_into_hidden_targets() {
    for (target, hidden_file) in HIDDEN_DIRECTORIES {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        write(&root, hidden_file, &secret_content());
        write(&root, "src/visible.txt", &format!("{PUBLIC}\n"));
        symlink(target, &root.join("src/foo"));

        let output = grep_tool(&root, SECRET);
        assert_no_secret(&output, target);
        assert!(!output.contains("src/foo"), "{target}: {output}");

        let visible = grep_tool(&root, PUBLIC);
        assert!(
            visible.contains("src/visible.txt:1:"),
            "{target}: the walk must still reach ordinary files: {visible}"
        );
    }
}

/// Acceptance 1 (file symlink): `Grep` must not read a hidden file through an
/// ordinary-named file link.
#[test]
fn grep_does_not_follow_a_file_symlink_into_hidden_targets() {
    for (target, hidden_file) in HIDDEN_FILES {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        write(&root, hidden_file, &secret_content());
        write(&root, "src/visible.txt", &format!("{PUBLIC}\n"));
        symlink(target, &root.join("src/cfg"));

        let output = grep_tool(&root, SECRET);
        assert_no_secret(&output, target);
        assert!(!output.contains("src/cfg"), "{target}: {output}");

        let visible = grep_tool(&root, PUBLIC);
        assert!(
            visible.contains("src/visible.txt:1:"),
            "{target}: the walk must still reach ordinary files: {visible}"
        );
    }
}

/// Acceptance 1 (file symlink): `Glob` must not report a hidden file through
/// an ordinary-named file link.
#[test]
fn glob_does_not_report_a_file_symlink_into_hidden_targets() {
    for (target, hidden_file) in HIDDEN_FILES {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        write(&root, hidden_file, &secret_content());
        write(&root, "src/visible.txt", &format!("{PUBLIC}\n"));
        symlink(target, &root.join("src/cfg"));

        let output = glob_tool(&root, "**/*");
        assert_no_secret(&output, target);
        assert!(!output.contains("src/cfg"), "{target}: {output}");
        assert!(
            output.contains("src/visible.txt"),
            "{target}: the walk must still list ordinary files: {output}"
        );
    }
}

/// Acceptance 1 (directory symlink): `Glob` does not follow directory links,
/// so no path below a hidden target appears (pinned; this was already green
/// before the fix).
#[test]
fn glob_does_not_follow_a_directory_symlink_into_hidden_targets() {
    for (target, hidden_file) in HIDDEN_DIRECTORIES {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        write(&root, hidden_file, &secret_content());
        write(&root, "src/visible.txt", &format!("{PUBLIC}\n"));
        symlink(target, &root.join("src/foo"));

        for pattern in ["**/*", "src/foo/**"] {
            let output = glob_tool(&root, pattern);
            assert_no_secret(&output, target);
            assert!(!output.contains("src/foo"), "{target} {pattern}: {output}");
        }

        let visible = glob_tool(&root, "**/*");
        assert!(
            visible.contains("src/visible.txt"),
            "{target}: the walk must still list ordinary files: {visible}"
        );
    }
}

/// Issue #1332 review B1: a `Read` directory listing must resolve a symlink
/// like the walkers do, or the same input lists names that `Glob` skips. The
/// five hidden kinds are absent; an ordinary directory link keeps its trailing
/// slash and an ordinary file is still listed.
#[test]
fn a_read_directory_listing_skips_symlinks_into_hidden_targets() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    write(&root, ".git/config", &secret_content());
    write(&root, ".commandagent/state.json", &secret_content());
    write(&root, "target/secret.txt", &secret_content());
    write(&root, "lib/real.txt", &format!("{PUBLIC}\n"));
    write(&root, "src/visible.txt", &format!("{PUBLIC}\n"));
    symlink("../.git", &root.join("src/foo"));
    symlink("../.git/config", &root.join("src/cfg"));
    symlink("../.commandagent", &root.join("src/ca"));
    symlink("../target", &root.join("src/buildout"));
    symlink(root.join("missing-target"), &root.join("src/broken_out"));
    symlink("../lib", &root.join("src/alias"));

    let listing = read_tool(&root, "src");
    let labels: Vec<&str> = listing.lines().collect();
    for hidden in ["foo/", "cfg", "ca/", "buildout/", "broken_out"] {
        assert!(
            !labels.contains(&hidden),
            "{hidden} must not be listed: {listing}"
        );
    }
    assert!(labels.contains(&"alias/"), "{listing}");
    assert!(labels.contains(&"visible.txt"), "{listing}");
}

/// Acceptance 2: a link that resolves outside the workspace is not followed or
/// reported (pinned; `sensitive_skip` already excluded it before the fix).
#[test]
fn symlinks_to_a_path_outside_the_workspace_are_not_followed() {
    let outside = tempfile::tempdir().unwrap();
    let outside_root = outside.path().canonicalize().unwrap();
    write(&outside_root, "secret.txt", &secret_content());

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "src/visible.txt", &format!("{PUBLIC}\n"));
    symlink(&outside_root, &root.join("src/out"));
    symlink(outside_root.join("secret.txt"), &root.join("src/out.txt"));

    let grep_output = grep_tool(&root, SECRET);
    assert_no_secret(&grep_output, "grep");
    assert!(!grep_output.contains("src/out"), "{grep_output}");
    assert!(
        grep_output.contains("workspace path(s) excluded by workspace policy"),
        "the exclusion notice must stay: {grep_output}"
    );

    let glob_output = glob_tool(&root, "**/*");
    assert_no_secret(&glob_output, "glob");
    assert!(!glob_output.contains("src/out"), "{glob_output}");
    assert!(
        glob_output.contains("workspace path(s) excluded by workspace policy"),
        "the exclusion notice must stay: {glob_output}"
    );
    assert!(
        glob_output.contains("src/visible.txt"),
        "the walk must still list ordinary files: {glob_output}"
    );
}

/// Acceptance 3: an ordinary directory link to ordinary workspace source keeps
/// its current behavior (`Grep` follows it; `Glob` does not follow directory
/// links).
#[test]
fn grep_follows_an_ordinary_directory_symlink_to_workspace_source() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "lib/real.txt", &format!("{PUBLIC}\n"));
    symlink("../lib", &root.join("src/alias"));

    let output = grep_tool(&root, PUBLIC);
    assert!(
        output.contains("src/alias/real.txt:1:"),
        "Grep keeps following ordinary directory links: {output}"
    );

    let globbed = glob_tool(&root, "src/alias/*");
    assert!(
        globbed.is_empty(),
        "Glob never followed directory links: {globbed}"
    );
}

/// Acceptance 3: an ordinary file link to ordinary workspace source keeps its
/// current behavior (`Grep` reads it; `Glob` lists its name).
#[test]
fn ordinary_file_symlinks_keep_their_behavior() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "lib/real.txt", &format!("{PUBLIC}\n"));
    symlink("../lib/real.txt", &root.join("src/alias.txt"));

    let output = grep_tool(&root, PUBLIC);
    assert!(
        output.contains("src/alias.txt:1:"),
        "Grep keeps reading ordinary file links: {output}"
    );

    let globbed = glob_tool(&root, "src/**/*.txt");
    assert!(
        globbed.contains("src/alias.txt"),
        "Glob keeps listing ordinary file links: {globbed}"
    );
}

/// Adversarial: a relative link chain (`a -> b`, `b -> ../.git`) is resolved
/// fully, so the hidden target stays hidden.
#[test]
fn grep_skips_a_symlink_chain_that_resolves_into_hidden() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    write(&root, ".git/config", &secret_content());
    symlink("b", &root.join("src/a"));
    symlink("../.git", &root.join("src/b"));

    let output = grep_tool(&root, SECRET);
    assert_no_secret(&output, "chain");
    assert!(!output.contains("src/a"), "{output}");
}

/// Adversarial: a broken link cannot be resolved, so it is skipped rather than
/// reported by `Glob` or read by `Grep` (fail-closed).
#[test]
fn broken_symlinks_are_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "src/visible.txt", &format!("{PUBLIC}\n"));
    symlink("../missing", &root.join("src/broken"));

    let globbed = glob_tool(&root, "**/*");
    assert!(!globbed.contains("src/broken"), "{globbed}");
    assert!(globbed.contains("src/visible.txt"), "{globbed}");

    let output = grep_tool(&root, SECRET);
    assert!(!output.contains("src/broken"), "{output}");
}

/// Issue #1325 review B1 and this Issue: the root and the resolved target are
/// compared after the same canonicalization, so a root spelled through the
/// macOS `/var` alias still finds the hidden target, and an ordinary link is
/// still followed.
#[test]
fn a_non_canonical_root_still_skips_hidden_symlink_targets() {
    let real_dir = tempfile::tempdir().unwrap();
    let real_root = real_dir.path().canonicalize().unwrap();
    write(&real_root, ".git/config", &secret_content());
    write(&real_root, "lib/real.txt", &format!("{PUBLIC}\n"));
    symlink("../.git", &real_root.join("src/foo"));
    symlink("../lib", &real_root.join("src/alias"));

    // The root passed to the tools is itself a symlink to the real root. This
    // is non-canonical on every OS, not only where the temporary directory
    // already has an alias (`/var` -> `/private/var` on macOS).
    let link_dir = tempfile::tempdir().unwrap();
    let root = link_dir.path().join("workspace");
    symlink(&real_root, &root);

    let hidden = grep_tool(&root, SECRET);
    assert_no_secret(&hidden, "non-canonical root");
    assert!(!hidden.contains("src/foo"), "{hidden}");

    let ordinary = grep_tool(&root, PUBLIC);
    assert!(
        ordinary.contains("src/alias/real.txt:1:"),
        "the guard must not refuse ordinary links under a non-canonical root: {ordinary}"
    );
}

/// Adversarial: a link replaced between two calls is judged by its current
/// target, so the second call cannot reach `.git`.
#[test]
fn a_replaced_symlink_is_judged_by_its_current_target() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    write(&root, ".git/config", &secret_content());
    write(&root, "lib/real.txt", &format!("{PUBLIC}\n"));
    let link = root.join("src/swap");
    symlink("../lib", &link);

    let ordinary = grep_tool(&root, PUBLIC);
    assert!(
        ordinary.contains("src/swap/real.txt:1:"),
        "the ordinary target must be followed before the replacement: {ordinary}"
    );

    std::fs::remove_file(&link).unwrap();
    symlink("../.git", &link);

    let hidden = grep_tool(&root, SECRET);
    assert_no_secret(&hidden, "replacement");
    assert!(!hidden.contains("src/swap"), "{hidden}");
}
