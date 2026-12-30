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

fn complete_nextjs_app() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src/app")).unwrap();
    std::fs::write(
        dir.path().join("package.json"),
        r#"{"dependencies":{"next":"^14.2.0","react":"^18.3.0","react-dom":"^18.3.0"},"devDependencies":{"typescript":"^5.5.0","@types/node":"^20.14.0","@types/react":"^18.3.0","@types/react-dom":"^18.3.0"},"scripts":{"build":"next build","dev":"next dev -p 3011"}}"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/app/page.tsx"),
        "export default function Page(){return null;}",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/app/layout.tsx"),
        "export default function Layout({children}:{children:React.ReactNode}){return children;}",
    )
    .unwrap();
    dir
}

#[test]
fn read_only_refuses_manifest_coherence_and_keeps_user_package_json_byte_identical() {
    use crate::planner::profiles::nextjs::repair_manifest_coherence;
    use crate::tools::allow_policy::{AllowTarget, install};
    use crate::tools::host_write::{TestEventsGuard, reset_for_tests};

    let dir = complete_nextjs_app();
    let package = dir.path().join("package.json");
    let user_package =
        r#"{"name":"user-web","scripts":{"build":"node build.js","dev":"next dev -p 4010"}}"#;
    std::fs::write(&package, user_package).unwrap();
    let events = dir.path().join(".commandagent/events.jsonl");
    let _events = TestEventsGuard::enter(&events);
    reset_for_tests();
    let _read_only = install(false, &[AllowTarget::Read]);
    assert!(!repair_manifest_coherence(dir.path(), "port 4010").unwrap());
    assert_eq!(std::fs::read_to_string(&package).unwrap(), user_package);
    let text = std::fs::read_to_string(&events).unwrap_or_default();
    assert!(
        text.contains(r#""event":"host_write_suppressed""#),
        "{text}"
    );
    assert!(text.contains(r#""path":"package.json""#), "{text}");
    assert!(text.contains(r#""trigger":"manifest_repair""#), "{text}");
    drop(_read_only);

    let _write = install(false, &[AllowTarget::Read, AllowTarget::Write]);
    assert!(repair_manifest_coherence(dir.path(), "port 4010").unwrap());
    let repaired = std::fs::read_to_string(&package).unwrap();
    assert_ne!(repaired, user_package);
    assert!(repaired.contains("next dev -p 4010"), "{repaired}");
    assert!(repaired.contains("next build"), "{repaired}");
}

#[test]
fn read_only_refuses_nested_web_package_repair_and_keeps_bytes() {
    use crate::planner::profiles::nextjs::repair_manifest_coherence;
    use crate::tools::allow_policy::{AllowTarget, install};
    use crate::tools::host_write::{TestEventsGuard, reset_for_tests};

    let dir = tempfile::tempdir().unwrap();
    let web = dir.path().join("web");
    std::fs::create_dir_all(web.join("src/app")).unwrap();
    let user_package = r#"{"name":"nested-web","scripts":{"dev":"next dev -p 4010"}}"#;
    std::fs::write(web.join("package.json"), user_package).unwrap();
    let events = dir.path().join(".commandagent/events.jsonl");
    let _events = TestEventsGuard::enter(&events);
    reset_for_tests();
    let _read_only = install(false, &[AllowTarget::Read]);
    assert!(!repair_manifest_coherence(dir.path(), "port 4010").unwrap());
    assert_eq!(
        std::fs::read_to_string(web.join("package.json")).unwrap(),
        user_package
    );
    let text = std::fs::read_to_string(&events).unwrap_or_default();
    assert!(
        text.contains(r#""event":"host_write_suppressed""#),
        "{text}"
    );
    assert!(text.contains(r#""path":"web/package.json""#), "{text}");
    assert!(text.contains(r#""trigger":"manifest_repair""#), "{text}");
}

#[test]
fn restore_regeneration_target_goes_through_the_host_write_entry() {
    use crate::tools::allow_policy::{AllowTarget, install};
    use crate::tools::host_write::{TestEventsGuard, reset_for_tests};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let config = config_for(&root);
    let events_path = config.eval_events_path.clone().unwrap();
    let target = root.join("src/app/page.tsx");
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    let generated = "export default function Page(){return <main>generated</main>;}\n";
    let before = "export default function Page(){return <main>before</main>;}\n";
    std::fs::write(&target, generated).unwrap();

    let _events = TestEventsGuard::enter(&events_path);
    reset_for_tests();
    let _read_only = install(false, &[AllowTarget::Read]);
    super::host_write_rollback::restore_regeneration_target(&config, &target, before.as_bytes());
    assert_eq!(std::fs::read_to_string(&target).unwrap(), generated);
    let text = std::fs::read_to_string(&events_path).unwrap_or_default();
    assert_eq!(
        text.matches(r#""event":"host_write_suppressed""#).count(),
        1,
        "{text}"
    );
    assert!(
        text.contains(r#""trigger":"compile_regeneration_restore""#),
        "{text}"
    );
    assert!(text.contains(r#""path":"src/app/page.tsx""#), "{text}");
    drop(_read_only);

    let _write = install(false, &[AllowTarget::Read, AllowTarget::Write]);
    super::host_write_rollback::restore_regeneration_target(&config, &target, before.as_bytes());
    assert_eq!(std::fs::read_to_string(&target).unwrap(), before);
    let text = std::fs::read_to_string(&events_path).unwrap_or_default();
    assert_eq!(
        text.matches(r#""event":"host_write_suppressed""#).count(),
        1,
        "the allowed restore must not emit another suppression: {text}"
    );
}
