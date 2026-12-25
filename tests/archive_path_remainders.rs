//! Pin the remaining archive-path strings in the acceptance grep scope.
//!
//! The scan covers `src/`, `tests/`, `gui/`, `scripts/ci.sh`, and `.github/`,
//! matching the Issue #1200 acceptance grep. Every hit must be listed by
//! file + needle + matching-line count; `tests/fixtures/management.sha256` is
//! allowed as a whole file because it is the frozen-original path manifest.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

const ARCHIVE: &str = concat!("workspace/", "management");
const DEV_REPORTS: &str = concat!("dev-", "reports");
const WHOLE_FILE_ALLOWS: &[&str] = &["tests/fixtures/management.sha256"];
const SKIPPED_DIRS: &[&str] = &["node_modules", ".git", "target", ".next", "out"];

const ALLOWED: &[(&str, &str, usize)] = &[
    ("gui/app/page.tsx", ARCHIVE, 1),
    ("gui/app/runs/page.tsx", ARCHIVE, 2),
    ("gui/scripts/session-index-smoke.mjs", ARCHIVE, 3),
    ("scripts/ci.sh", ARCHIVE, 2),
    ("src/bin/gui_server.rs", ARCHIVE, 2),
    ("src/planner/ingest_plan_synthesis.rs", ARCHIVE, 1),
    ("src/planner/profile_behavior.rs", ARCHIVE, 1),
    ("src/tui/boundary_shell/band_catalog.rs", ARCHIVE, 13),
    ("src/tui/boundary_shell/family_catalog.rs", ARCHIVE, 6),
    (
        "tests/bash_guard/issue628_bash_parent_home_dd.rs",
        ARCHIVE,
        1,
    ),
    (
        "tests/bash_guard/issue628_bash_parent_home_dd.rs",
        DEV_REPORTS,
        1,
    ),
    (
        "tests/bash_guard/issue637_bash_option_working_directory.rs",
        ARCHIVE,
        1,
    ),
    (
        "tests/bash_guard/issue637_bash_option_working_directory.rs",
        DEV_REPORTS,
        1,
    ),
    ("tests/bash_guard/issue641_bash_brace_home.rs", ARCHIVE, 1),
    (
        "tests/bash_guard/issue641_bash_brace_home.rs",
        DEV_REPORTS,
        1,
    ),
    (
        "tests/bash_guard/issue645_bash_option_directory_variants.rs",
        ARCHIVE,
        1,
    ),
    (
        "tests/bash_guard/issue645_bash_option_directory_variants.rs",
        DEV_REPORTS,
        1,
    ),
    (
        "tests/corpus/apps/issue439-node-evidence/provenance.md",
        ARCHIVE,
        1,
    ),
    (
        "tests/corpus/apps/issue448-nextjs-promotion/provenance.json",
        ARCHIVE,
        5,
    ),
    (
        "tests/corpus/apps/issue457-nextjs-contracts/provenance.json",
        ARCHIVE,
        1,
    ),
    (
        "tests/corpus/apps/issue467-json-control/recognition-and-stage.json",
        ARCHIVE,
        1,
    ),
    (
        "tests/corpus/apps/issue475-store-preflight/README.md",
        DEV_REPORTS,
        1,
    ),
    (
        "tests/corpus/apps/issue484-package-script-formation/README.md",
        DEV_REPORTS,
        1,
    ),
    (
        "tests/corpus/apps/issue484-package-script-formation/source-manifest.json",
        ARCHIVE,
        1,
    ),
    (
        "tests/corpus/apps/issue485-scaffold-completion/source-manifest.json",
        ARCHIVE,
        5,
    ),
    (
        "tests/corpus/apps/nextjs-domain-preset-routing/review-controls.json",
        ARCHIVE,
        1,
    ),
    (
        "tests/eval/test_goal_verify_recovery_a15.py",
        DEV_REPORTS,
        4,
    ),
    ("tests/eval/test_issue523_dev_scripts.py", ARCHIVE, 1),
    (
        "tests/fixtures/band-catalog/band_summary_data.md",
        ARCHIVE,
        1,
    ),
    (
        "tests/fixtures/ingest-candidate-accounting/elev-006-compound-selectors.json",
        ARCHIVE,
        1,
    ),
    (
        "tests/fixtures/ingest-source-binding/elev-006-document-year-context.json",
        ARCHIVE,
        1,
    ),
    (
        "tests/fixtures/ingest-source-binding/elev-007-candidate-id-resolution.json",
        ARCHIVE,
        1,
    ),
    ("tests/gui_read_only_guard.rs", ARCHIVE, 2),
    ("tests/gui_server.rs", ARCHIVE, 10),
    ("tests/issue504_gui_redaction.rs", ARCHIVE, 5),
    ("tests/release_distribution.rs", ARCHIVE, 5),
    ("tests/test_codex_orchestrate.py", ARCHIVE, 3),
    ("tests/test_codex_orchestrate.py", DEV_REPORTS, 8),
];

fn collect_files(root: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if path.is_dir() {
            if !SKIPPED_DIRS.contains(&name.as_ref()) {
                collect_files(&path, files);
            }
        } else if path.is_file() {
            files.push(path);
        }
    }
}

fn scan(root: &Path) -> BTreeMap<(String, &'static str), usize> {
    let mut files = Vec::new();
    for dir in ["src", "tests", "gui", ".github"] {
        collect_files(&root.join(dir), &mut files);
    }
    let ci = root.join("scripts/ci.sh");
    if ci.is_file() {
        files.push(ci);
    }
    let mut counts = BTreeMap::new();
    for path in files {
        let relative = path
            .strip_prefix(root)
            .expect("repo-relative path")
            .to_string_lossy()
            .replace('\\', "/");
        if WHOLE_FILE_ALLOWS.contains(&relative.as_str()) {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        for needle in [ARCHIVE, DEV_REPORTS] {
            let count = text.lines().filter(|line| line.contains(needle)).count();
            if count > 0 {
                counts.insert((relative.clone(), needle), count);
            }
        }
    }
    counts
}

#[test]
fn archive_path_remainders_match_the_allowlist() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let actual = scan(root);
    let mut expected = BTreeMap::new();
    for (path, needle, count) in ALLOWED {
        let previous = expected.insert(((*path).to_string(), *needle), *count);
        assert!(previous.is_none(), "duplicate allowance: {path} {needle}");
    }
    let mut failures = Vec::new();
    for (key, count) in &actual {
        match expected.get(key) {
            None => failures.push(format!(
                "unlisted archive path remainder: {} contains `{}` ({} lines)",
                key.0, key.1, count
            )),
            Some(declared) if declared != count => failures.push(format!(
                "archive path remainder count changed: {} contains `{}` ({} != declared {})",
                key.0, key.1, count, declared
            )),
            Some(_) => {}
        }
    }
    for ((path, needle), declared) in &expected {
        if actual.get(&(path.clone(), *needle)) != Some(declared) {
            failures.push(format!(
                "stale archive path allowance: {path} `{needle}` ({declared})"
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "archive path remainder table drifted:\n{}",
        failures.join("\n")
    );
}
