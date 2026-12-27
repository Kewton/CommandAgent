#![cfg(test)]

use std::path::Path;

use clap::Parser;

use crate::cli::Cli;
use crate::planner::runner::final_acceptance::{
    snapshot_last_known_good_sources, try_compile_rollback_after_repair_exhaustion,
};
use crate::planner::runner::{CompileError, Config, VerificationReport};

const NEXTJS_PROFILE: &str = concat!("next", "js");

fn config_for(root: &Path) -> Config {
    let mut config = Config::from_cli(Cli::parse_from([
        "commandagent",
        "--cwd",
        root.to_str().unwrap(),
        "--profile",
        NEXTJS_PROFILE,
    ]))
    .unwrap();
    config.eval_events_path = Some(root.join(".commandagent/runs/issue1609/events.jsonl"));
    config
}

fn failing_report(path: &str) -> VerificationReport {
    let mut report = VerificationReport::pass();
    report.push_compile_errors(
        "npm run build",
        vec![CompileError {
            path: path.to_string(),
            line: 1,
            column: 1,
            message: "Expected ';'".to_string(),
            excerpt: "1 | BROKEN".to_string(),
            symbol: None,
            route_bound: Some(true),
        }],
    );
    report
}

#[test]
fn read_only_refuses_compile_rollback_without_recording_restored_paths() {
    use crate::tools::allow_policy::{AllowTarget, install};
    use crate::tools::host_write::{TestEventsGuard, reset_for_tests};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let config = config_for(&root);
    let events_path = config.eval_events_path.clone().unwrap();
    let source = root.join("src/app/page.tsx");
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::write(
        &source,
        "export default function Page(){return <main>ok</main>;}\n",
    )
    .unwrap();
    snapshot_last_known_good_sources(
        &config,
        "phase",
        Some("p1"),
        NEXTJS_PROFILE,
        "goal",
        &["src/app/page.tsx".to_string()],
    );
    std::fs::write(
        &source,
        "export default function Page(){return <main>broken</main>;}\n",
    )
    .unwrap();
    let _events = TestEventsGuard::enter(&events_path);
    reset_for_tests();
    let _policy = install(false, &[AllowTarget::Read]);

    let report = failing_report("src/app/page.tsx");
    let outcome = try_compile_rollback_after_repair_exhaustion(
        &config,
        NEXTJS_PROFILE,
        "goal",
        "phase-one",
        "prompt",
        &report,
        "bounded_repair_exhausted",
    )
    .unwrap();
    assert!(outcome.is_none());
    assert_eq!(
        std::fs::read_to_string(&source).unwrap(),
        "export default function Page(){return <main>broken</main>;}\n"
    );
    let events = std::fs::read_to_string(&events_path).unwrap_or_default();
    assert!(
        events.contains(r#""event":"host_write_suppressed""#),
        "{events}"
    );
    assert!(
        events.contains(r#""trigger":"compile_rollback""#),
        "{events}"
    );
    assert!(
        !events.contains(r#""event":"compile_rollback_applied""#),
        "{events}"
    );
}
