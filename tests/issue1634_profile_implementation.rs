//! Issue #1634: the profile of the run decides which files are its
//! implementation.

use std::path::Path;

use commandagent::minimal_loop::completion::CompletionContract;
use commandagent::minimal_loop::evidence::RuntimeAcceptanceReport;

const PAGE: &str = "export default function Page() {\n  return <main>hello</main>;\n}\n";
const LAYOUT: &str = "export default function Layout({ children }: { children: React.ReactNode }) {\n  return <html><body>{children}</body></html>;\n}\n";
const ROUTE: &str = "export async function GET() {\n  return Response.json({ ok: true });\n}\n";
const NEXT_PACKAGE: &str =
    "{\"scripts\":{\"build\":\"next build\"},\"dependencies\":{\"next\":\"15\"}}\n";
const PROGRAM: &str = "import sys\n\n\ndef main():\n    print(len(sys.stdin.read().split()))\n\n\nif __name__ == \"__main__\":\n    main()\n";

const PROFILES: [&str; 6] = [
    "python-cli",
    "data",
    "ingest",
    "generic+paths",
    "generic",
    "nextjs",
];
const EXTRAS: [&str; 5] = ["none", "page", "layout", "route", "web"];

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    std::fs::write(path, content).expect("write");
}

fn extra_files(root: &Path, extra: &str, nextjs: bool) {
    match extra {
        "none" => {}
        "page" if nextjs => write(root, "src/app/about/page.tsx", PAGE),
        "page" => write(root, "src/app/page.tsx", PAGE),
        "layout" => write(root, "src/app/layout.tsx", LAYOUT),
        "route" => write(root, "src/app/api/health/route.ts", ROUTE),
        "web" => {
            write(root, "web/package.json", NEXT_PACKAGE);
            write(root, "web/src/app/page.tsx", PAGE);
        }
        other => panic!("unknown extra {other}"),
    }
}

/// Writes the project of `profile` and returns its required paths.
fn project(root: &Path, profile: &str, implemented: bool) -> Vec<&'static str> {
    let (program, required): (&str, Vec<&'static str>) = match profile {
        "python-cli" => {
            write(root, "pyproject.toml", "[project]\nname = \"wc\"\n");
            write(root, "README.md", "# wc\n");
            (
                "src/wc/main.py",
                vec!["pyproject.toml", "src/wc/main.py", "README.md"],
            )
        }
        "data" | "ingest" => {
            write(root, "output/report.md", "# report\n");
            (
                "pipeline/main.py",
                vec!["pipeline/main.py", "output/report.md"],
            )
        }
        "generic+paths" => ("tool.py", vec!["tool.py"]),
        "generic" => ("tool.py", vec![]),
        "nextjs" => {
            write(root, "package.json", NEXT_PACKAGE);
            write(root, "src/app/globals.css", "body { margin: 0; }\n");
            if implemented {
                write(
                    root,
                    "src/app/page.tsx",
                    "import Game from \"../components/Game\";\nexport default function Page() {\n  return <Game />;\n}\n",
                );
                write(
                    root,
                    "src/components/Game.tsx",
                    "export default function Game() {\n  return <section>game</section>;\n}\n",
                );
            }
            return vec!["src/app/page.tsx", "src/components/Game.tsx"];
        }
        other => panic!("unknown profile {other}"),
    };
    if implemented {
        write(root, program, PROGRAM);
    }
    required
}

fn contract(profile: Option<&str>, required: &[&str]) -> CompletionContract {
    let implementation = vec!["implementation".to_string()];
    serde_json::from_value(serde_json::json!({
        "required_paths": required,
        "profile": profile,
        "required_capabilities": implementation,
        "required_evidence": ["implementation_artifact"],
        "required_obligations": implementation,
    }))
    .expect("contract")
}

fn report(profile: &str, extra: &str, implemented: bool) -> RuntimeAcceptanceReport {
    let dir = tempfile::tempdir().expect("tempdir");
    let required = project(dir.path(), profile, implemented);
    extra_files(dir.path(), extra, profile == "nextjs");
    let profile = profile.trim_end_matches("+paths");
    contract(Some(profile), &required).runtime_acceptance_report(dir.path())
}

fn cell(report: &RuntimeAcceptanceReport) -> String {
    if report.passed {
        return "pass".to_string();
    }
    let mut parts = Vec::new();
    if report
        .missing_evidence
        .iter()
        .any(|item| item == "implementation_artifact")
    {
        parts.push("no-impl");
    }
    if !report.missing_obligations.is_empty() {
        parts.push("no-oblig");
    }
    if report
        .weak_evidence
        .iter()
        .any(|item| item.starts_with("non_implementation_obligation_only"))
    {
        parts.push("non-impl-only");
    }
    parts.join("+")
}

const NO_IMPLEMENTATION: &str = "no-impl+no-oblig+non-impl-only";

fn assert_rows(implemented: bool, expected: &[(&str, [&str; 5])]) {
    for (profile, row) in expected {
        let actual = EXTRAS.map(|extra| cell(&report(profile, extra, implemented)));
        assert_eq!(
            actual.each_ref().map(String::as_str),
            *row,
            "{profile} implemented={implemented} columns={EXTRAS:?}"
        );
    }
    assert_eq!(expected.len(), PROFILES.len());
    assert!(
        PROFILES
            .iter()
            .all(|name| expected.iter().any(|(profile, _)| profile == name))
    );
}

/// A correct result keeps the grade it has without the extra files.
///
/// Before Issue #1634 the python-cli, data and ingest rows read
/// `pass, non-impl-only, NO_IMPLEMENTATION, non-impl-only, non-impl-only`.
/// The generic rows are judged here without a run, so every file counts. In a
/// run, a generic profile counts the files it created or changed
/// (`tests/issue1635_attribution.rs`).
#[test]
fn a_correct_result_keeps_its_grade_beside_app_router_files() {
    assert_rows(
        true,
        &[
            ("python-cli", ["pass"; 5]),
            ("data", ["pass"; 5]),
            ("ingest", ["pass"; 5]),
            (
                "generic+paths",
                [
                    "pass",
                    "non-impl-only",
                    NO_IMPLEMENTATION,
                    "non-impl-only",
                    "non-impl-only",
                ],
            ),
            (
                "generic",
                ["pass", "pass", "no-impl+no-oblig", "pass", "pass"],
            ),
            ("nextjs", ["pass"; 5]),
        ],
    );
}

/// The runtime report itself names a missing implementation.
///
/// Before Issue #1634 a page, route or nested app satisfied the python-cli,
/// data and ingest rows (`non-impl-only` instead of NO_IMPLEMENTATION). The
/// generic rows are judged without a run, so every file counts. A page or route
/// added to a Next.js project is that project's own implementation.
#[test]
fn a_missing_implementation_is_reported_beside_app_router_files() {
    let page_counts = [
        "no-impl+no-oblig",
        "pass",
        "no-impl+no-oblig",
        "pass",
        "pass",
    ];
    assert_rows(
        false,
        &[
            ("python-cli", [NO_IMPLEMENTATION; 5]),
            ("data", [NO_IMPLEMENTATION; 5]),
            ("ingest", [NO_IMPLEMENTATION; 5]),
            ("generic+paths", page_counts),
            ("generic", page_counts),
            ("nextjs", page_counts),
        ],
    );
}

/// A Next.js application whose second component no page imports.
fn unimported_component_project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    write(dir.path(), "package.json", NEXT_PACKAGE);
    write(dir.path(), "src/app/page.tsx", PAGE);
    write(
        dir.path(),
        "src/components/Unused.tsx",
        "export default function Unused() {\n  return <section>unused</section>;\n}\n",
    );
    dir
}

fn assert_refuses_unimported_component(report: &RuntimeAcceptanceReport, case: &str) {
    assert!(!report.passed, "{case}: {report:?}");
    let component = report
        .artifact_obligations
        .iter()
        .find(|artifact| artifact.path == "src/components/Unused.tsx")
        .expect("component obligation");
    assert!(!component.satisfies_implementation, "{case}: {report:?}");
}

/// A contract without a profile does not weaken the Next.js check: neither
/// with no run profile, nor with a Next.js or generic run.
#[test]
fn a_contract_without_a_profile_keeps_the_nextjs_check() {
    let dir = unimported_component_project();
    let bare = contract(None, &["src/components/Unused.tsx"]);
    assert_refuses_unimported_component(&bare.runtime_acceptance_report(dir.path()), "none");
    for run_profile in ["", "generic", "default", "nextjs"] {
        assert_refuses_unimported_component(
            &bare.runtime_acceptance_report_for_run(dir.path(), run_profile),
            run_profile,
        );
    }
}

#[test]
fn the_contract_profile_takes_precedence_over_the_run_profile() {
    let dir = unimported_component_project();
    let nextjs = contract(Some("nextjs"), &["src/components/Unused.tsx"]);
    assert_refuses_unimported_component(
        &nextjs.runtime_acceptance_report_for_run(dir.path(), "python-cli"),
        "nextjs contract",
    );
}

#[test]
fn the_run_profile_applies_when_the_contract_has_none() {
    let dir = tempfile::tempdir().expect("tempdir");
    let required = project(dir.path(), "python-cli", true);
    extra_files(dir.path(), "page", false);
    let bare = contract(None, &required);
    assert!(!bare.runtime_acceptance_report(dir.path()).passed);
    let report = bare.runtime_acceptance_report_for_run(dir.path(), "python-cli");
    assert!(report.passed, "{report:?}");
}

/// A separate program reads nothing only the application uses, and keeps what
/// it names itself.
#[test]
fn a_component_no_page_imports_is_not_a_python_implementation() {
    let dir = tempfile::tempdir().expect("tempdir");
    let required = project(dir.path(), "python-cli", false);
    write(dir.path(), "package.json", NEXT_PACKAGE);
    write(dir.path(), "src/app/page.tsx", PAGE);
    write(
        dir.path(),
        "src/components/Unused.tsx",
        "export default function Unused() {\n  return <section>unused</section>;\n}\n",
    );
    let report = contract(Some("python-cli"), &required).runtime_acceptance_report(dir.path());
    assert!(
        report
            .missing_evidence
            .contains(&"implementation_artifact".to_string()),
        "{report:?}"
    );
    let named =
        contract(Some("python-cli"), &["src/app/page.tsx"]).runtime_acceptance_report(dir.path());
    assert!(named.passed, "{named:?}");
}

const FRAMEWORK_FILES: [&str; 4] = [
    "middleware",
    "proxy",
    "instrumentation",
    "instrumentation-client",
];
const HANDLER: &str = "import { session } from \"./auth-session\";\nexport function middleware() {\n  return session();\n}\n";
const SESSION: &str = "export function session() {\n  return new Response(\"ok\");\n}\n";

/// Writes the file Next.js reads by name, and what only it imports, into
/// `folder` of the project.
fn framework_file(root: &Path, folder: &str, name: &str, extension: &str) {
    write(root, &format!("{folder}{name}.{extension}"), HANDLER);
    write(root, &format!("{folder}auth-session.{extension}"), SESSION);
}

/// The middleware of an application with sign-in is not the program of a
/// python-cli, data or ingest run: without the program the report names the
/// missing implementation, and with it the run passes.
#[test]
fn a_file_next_reads_by_name_is_the_application_s_own() {
    for profile in ["python-cli", "data", "ingest"] {
        for name in FRAMEWORK_FILES {
            for (project_folder, folder, extension) in [
                ("", "", "ts"),
                ("", "src/", "js"),
                ("web/", "web/", "js"),
                ("web/", "web/src/", "ts"),
            ] {
                for implemented in [true, false] {
                    let dir = tempfile::tempdir().expect("tempdir");
                    let required = project(dir.path(), profile, implemented);
                    write(
                        dir.path(),
                        &format!("{project_folder}src/app/page.tsx"),
                        PAGE,
                    );
                    framework_file(dir.path(), folder, name, extension);
                    let report =
                        contract(Some(profile), &required).runtime_acceptance_report(dir.path());
                    assert_eq!(
                        cell(&report),
                        if implemented {
                            "pass"
                        } else {
                            NO_IMPLEMENTATION
                        },
                        "{profile} {folder}{name}.{extension} implemented={implemented}"
                    );
                }
            }
        }
    }
}

fn counts_as_implementation(root: &Path, required: &[&str]) -> bool {
    !contract(Some("python-cli"), required)
        .runtime_acceptance_report(root)
        .missing_evidence
        .contains(&"implementation_artifact".to_string())
}

/// The same names stay ordinary sources where no App Router entry is, and an
/// application's own one still counts when the run names it or another
/// program uses it.
#[test]
fn a_file_of_that_name_counts_where_it_is_not_only_the_application_s() {
    for name in FRAMEWORK_FILES {
        let dir = tempfile::tempdir().expect("tempdir");
        framework_file(dir.path(), "src/", name, "ts");
        assert!(
            counts_as_implementation(dir.path(), &[]),
            "no router {name}"
        );

        // The router of a nested project says nothing about the folder above.
        write(dir.path(), "web/src/app/page.tsx", PAGE);
        assert!(counts_as_implementation(dir.path(), &[]), "nested {name}");

        write(dir.path(), "src/app/page.tsx", PAGE);
        assert!(!counts_as_implementation(dir.path(), &[]), "router {name}");
        let file = format!("src/{name}.ts");
        assert!(
            counts_as_implementation(dir.path(), &[file.as_str()]),
            "named {name}"
        );
        write(
            dir.path(),
            "tools/run.mjs",
            &format!("import {{ middleware }} from \"../src/{name}\";\nmiddleware();\n"),
        );
        assert!(counts_as_implementation(dir.path(), &[]), "shared {name}");
    }
}
