//! Isolation ratchet (Issue #1040).
//!
//! Tests share one process: its panic hook, its environment, the TUI's global
//! presentation state, and every descriptor open for writing when another test
//! thread forks. Stage 1 (#1010, #1012, #993, #984, #996, #1029, #995, #968,
//! #992) closed the holes that touched that state outside a guard. This test
//! keeps the kinds of line that opened them from growing: it counts them per
//! file in `src/` and `tests/` and fails when a file goes over its limit, or
//! when a file without a limit has one.
//!
//! - R1: a line naming `set_hook` or `take_hook` (the process panic hook).
//! - R2: a line calling `set_var(` or `remove_var(`, and, in test code, a line
//!   naming `RuntimeEnvironmentGuard::install` (the three production calls are
//!   production code, so they are not counted).
//! - R3: in test code, a line passing an exec mode (`0o[0-7]?[157][0-7][0-7]`)
//!   to `set_mode`/`from_mode`/`set_permissions`; a line using a `const` or
//!   `static` whose declaration line has an exec-mode literal (`0o...`) or
//!   string (`"755"`, `"6755"`) in one of those calls (the declaration line is
//!   not counted); a `stage(path, None, <exec mode>)` line (literal or that
//!   kind of constant) inside a test `fn` that also writes the same path
//!   expression in-process with `fs::write`, `File::create`, or a chained
//!   `OpenOptions::new()`/`File::options()` with `.write(true)` and `.open`
//!   (`File::options()` is treated the same as `OpenOptions::new()`); and a
//!   line naming `fs::copy`. Whether a copy is an executable cannot be told
//!   from the line, so every `fs::copy` line in test code is counted (stricter
//!   than the Issue's text).
//!   S2 pairs paths by identifier spelling only (after direct `&` and
//!   `.as_path()` normalization): aliases, `clone()`, `join()`, a path or
//!   mode returned by another function, a computed mode (`format!`), an
//!   `OpenOptions` builder kept in a variable instead of chained to `.open`,
//!   and `.append(true)` without `.write(true)` are not caught. A `const` or
//!   `static` is collected only when its declaration line is test code and
//!   holds an exec-mode literal (`0o...`) or quoted mode (`"755"`): a
//!   constant defined outside test code, with its literal on another line, or
//!   derived from another constant is not caught (its use in S1 must be the
//!   name itself on the same line as the mode call, and in S2 the mode must be
//!   the constant name directly or after `&`).
//! - R4: in test code, a line naming a test entry into the TUI global state
//!   (`render_current_plan`, `render_status_card`, `set_plan_for_test`).
//!
//! Lines are counted, not tokens; comment and doc-comment lines are not
//! counted. Test code is all of `tests/` and, in `src/`, what
//! `classified_rust_lines` (copied unchanged from `tests/generality_guardrails.rs`)
//! marks as test, plus two additions kept outside that function: a
//! `#[cfg(all(test, ...))]` attribute opens test code as `#[cfg(test)]` does,
//! and a file declared by a module item under `#[cfg(test)]` (or brought in by
//! `include!` from test code) is test code as a whole.
//!
//! The limits are the counts at the commit that added this test. Lower a limit
//! in the change that removes lines; never raise one to admit growth.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use Rule::{Env, ExecMode, FsCopy, PanicHook, TuiGlobal};

/// This file holds every token as a string literal, so counting it would only
/// count the guard itself. It is the one file left out.
const THIS_FILE: &str = "tests/test_isolation_guardrails.rs";

/// Forms that name a file the classification could not resolve. Each one would
/// leave a test file counted as production, so a new one fails the guard
/// instead of passing silently.
const KNOWN_UNRESOLVED: &[&str] = &[];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Rule {
    PanicHook,
    Env,
    ExecMode,
    FsCopy,
    TuiGlobal,
}

impl Rule {
    const ALL: [Rule; 5] = [PanicHook, Env, ExecMode, FsCopy, TuiGlobal];

    fn id(self) -> &'static str {
        match self {
            PanicHook => "R1 (panic hook)",
            Env => "R2 (environment)",
            ExecMode => "R3 (exec mode)",
            FsCopy => "R3 (fs::copy)",
            TuiGlobal => "R4 (TUI global)",
        }
    }

    fn fix(self) -> &'static str {
        match self {
            PanicHook => {
                "Install a panic hook only through the shared guarded hook in src/cli_panic_boundary.rs, or run the test in a separate process."
            }
            Env => {
                "Change the environment only under the binary's environment guard (its lock), or in a child process; install RuntimeEnvironmentGuard in tests only under that guard."
            }
            ExecMode => {
                "Write the executable outside this process (a separate-process helper of the copy_a_program_elsewhere kind) or under a guard, so no descriptor open for writing reaches a forked child (ETXTBSY)."
            }
            FsCopy => {
                "If the copy is an executable, copy it in a separate process with a helper of the copy_a_program_elsewhere kind; if nothing executes it, put one copy helper in one place and call that."
            }
            TuiGlobal => {
                "Read or set the TUI global presentation state only in a separate process."
            }
        }
    }

    fn matches(self, line: &str, test_code: bool, exec_mode: &regex::Regex) -> bool {
        match self {
            PanicHook => line.contains("set_hook") || line.contains("take_hook"),
            Env => {
                line.contains("set_var(")
                    || line.contains("remove_var(")
                    || (test_code && line.contains("RuntimeEnvironmentGuard::install"))
            }
            ExecMode => {
                test_code
                    && exec_mode.is_match(line)
                    && ["set_mode", "from_mode", "set_permissions"]
                        .iter()
                        .any(|name| line.contains(name))
            }
            FsCopy => test_code && line.contains("fs::copy"),
            TuiGlobal => {
                test_code
                    && [
                        "render_current_plan",
                        "render_status_card",
                        "set_plan_for_test",
                    ]
                    .iter()
                    .any(|name| line.contains(name))
            }
        }
    }
}

/// Per-file limits: the counts at the commit that added this test. Lower them;
/// never raise them.
const LIMITS: &[(&str, Rule, usize)] = &[
    ("src/cli_pack.rs", Env, 12),
    ("src/cli_panic_boundary.rs", PanicHook, 9),
    ("src/planner/runner/acceptance/issue507_tests.rs", Env, 1),
    ("src/startup_credentials.rs", Env, 9),
    ("src/structured_budget/entry_tests.rs", Env, 2),
    ("src/tools/profile_tools/effects.rs", Env, 55),
    ("src/tui/presentation.rs", TuiGlobal, 5),
    ("tests/artifact_check_diagnostics.rs", Env, 6),
    ("tests/artifact_contract_checks.rs", Env, 10),
    ("tests/artifact_repair_recheck.rs", Env, 1),
    ("tests/budget_closing.rs", Env, 2),
    ("tests/completion_obligation_review.rs", Env, 3),
    ("tests/conformance/mod.rs", Env, 1),
    ("tests/final_repair_early_completion.rs", Env, 1),
    ("tests/issue459_recovery.rs", FsCopy, 3),
    ("tests/issue502_os_sandbox_read.rs", Env, 3),
    ("tests/issue521_config_resolution.rs", Env, 5),
    ("tests/operator_check.rs", Env, 2),
    ("tests/output_limit_feedback.rs", Env, 2),
    ("tests/profile_tool_commit.rs", Env, 2),
    ("tests/profile_tool_registration.rs", Env, 3),
    ("tests/profile_tool_registration_tui.rs", Env, 2),
    ("tests/profile_tool_schema.rs", Env, 2),
    ("tests/profile_tool_schema_feedback.rs", Env, 2),
    ("tests/profile_tool_schema_responses.rs", Env, 4),
    ("tests/protection_coverage_audit.rs", Env, 1),
    ("tests/requirement_plan.rs", Env, 3),
    ("tests/structured_stage_receipts.rs", Env, 5),
    ("tests/support/issue459_replay.rs", FsCopy, 1),
];

/// Which test-code additions run outside `classified_rust_lines`. The real
/// count uses both; the controls switch each off to show what it adds.
#[derive(Debug, Clone, Copy)]
struct Boundary {
    cfg_all_test: bool,
    declared_files: bool,
}

const FULL: Boundary = Boundary {
    cfg_all_test: true,
    declared_files: true,
};

type Counts = BTreeMap<(String, Rule), usize>;

#[test]
fn isolation_lines_stay_within_their_per_file_limits() {
    let tree = repository_tree();
    let (counts, unresolved) = count_tree(&tree, FULL);
    let (again, _) = count_tree(&tree, FULL);
    assert_eq!(counts, again, "the count is not deterministic");

    let known: BTreeSet<String> = KNOWN_UNRESOLVED.iter().map(|s| s.to_string()).collect();
    assert_eq!(
        unresolved, known,
        "test-code module declarations or include! forms that name no file this guard can resolve; their lines would count as production. Make the form resolvable here or name it in KNOWN_UNRESOLVED and in docs/dev/dev-guardrails.md."
    );

    let mut seen = BTreeSet::new();
    for (path, rule, limit) in LIMITS {
        assert!(
            seen.insert((*path, *rule)),
            "duplicate limit for {path} {rule:?}"
        );
        assert!(
            *limit > 0,
            "{path} {rule:?}: drop a limit of 0 instead of keeping it"
        );
    }

    let violations = violations(&counts, &limit_map(LIMITS));
    assert!(violations.is_empty(), "{}", violations.join("\n"));
}

#[test]
fn each_rule_turns_red_when_a_line_is_added_and_green_when_it_is_removed() {
    let lines = [
        (PanicHook, "        let previous = std::panic::take_hook();"),
        (
            Env,
            "        unsafe { std::env::set_var(\"KEY\", \"value\") };",
        ),
        (
            ExecMode,
            "        std::fs::set_permissions(&path, Permissions::from_mode(0o755)).unwrap();",
        ),
        (FsCopy, "        std::fs::copy(&source, &target).unwrap();"),
        (TuiGlobal, "        let card = render_status_card(&config);"),
    ];
    for (rule, line) in lines {
        let path = "src/sample.rs";
        let base = sample_source(&[line]);
        let grown = sample_source(&[line, line]);
        let limits = limit_map(&[(path, rule, 1)]);

        let green = violations(&count_one(path, &base), &limits);
        assert!(green.is_empty(), "{rule:?} base: {green:?}");

        let red = violations(&count_one(path, &grown), &limits);
        assert_eq!(red.len(), 1, "{rule:?} grown: {red:?}");
        let message = &red[0];
        for part in [
            path,
            rule.id(),
            "2 lines",
            "over its limit of 1 by 1",
            rule.fix(),
        ] {
            assert!(message.contains(part), "{rule:?}: {message} lacks {part}");
        }
        assert!(message.contains("Never raise"), "{message}");

        let removed = violations(&count_one(path, &base), &limits);
        assert!(removed.is_empty(), "{rule:?} removed: {removed:?}");

        let comment = format!("        // {}", line.trim());
        let commented = sample_source(&[line, comment.as_str()]);
        let commented = violations(&count_one(path, &commented), &limits);
        assert!(commented.is_empty(), "{rule:?} comment: {commented:?}");
    }
}

#[test]
fn r3_catches_an_exec_mode_constant_at_its_use_not_its_definition() {
    let definition = "        const EXEC_MODE: u32 = 0o755;";
    let use_line =
        "        std::fs::set_permissions(&path, Permissions::from_mode(EXEC_MODE)).unwrap();";
    let path = "src/sample.rs";
    let limits = limit_map(&[(path, ExecMode, 1)]);

    let definition_only = count_one(path, &sample_source(&[definition]));
    assert_eq!(count_of(&definition_only, path, ExecMode), 0);
    assert!(violations(&definition_only, &limits).is_empty());

    let one_use = count_one(path, &sample_source(&[definition, use_line]));
    assert_eq!(count_of(&one_use, path, ExecMode), 1, "{one_use:?}");
    assert!(violations(&one_use, &limits).is_empty(), "{one_use:?}");

    let static_definition = "        static EXEC_STATIC: u32 = 0o755;";
    let static_use =
        "        std::fs::set_permissions(&path, Permissions::from_mode(EXEC_STATIC)).unwrap();";
    let one_static = count_one(path, &sample_source(&[static_definition, static_use]));
    assert_eq!(count_of(&one_static, path, ExecMode), 1, "{one_static:?}");

    let two_uses = count_one(path, &sample_source(&[definition, use_line, use_line]));
    assert_eq!(count_of(&two_uses, path, ExecMode), 2);
    let red = violations(&two_uses, &limits);
    assert_eq!(red.len(), 1, "{red:?}");
    assert!(red[0].contains(ExecMode.id()));

    let other_name = "        const EXEC_MODE_OTHER: u32 = 0o755;";
    let near_miss = count_one(path, &sample_source(&[other_name, use_line]));
    assert_eq!(
        count_of(&near_miss, path, ExecMode),
        0,
        "an identifier that only shares a prefix is not the constant"
    );

    let comment = format!("        // {}", use_line.trim());
    let commented = count_one(path, &sample_source(&[definition, comment.as_str()]));
    assert_eq!(count_of(&commented, path, ExecMode), 0);

    let no_exec_mode =
        "        std::fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();";
    let fixed = count_one(path, &sample_source(&[definition, no_exec_mode]));
    assert_eq!(count_of(&fixed, path, ExecMode), 0);
    assert!(violations(&fixed, &limits).is_empty());
}

#[test]
fn r3_catches_a_stage_chmod_after_an_in_process_write_to_the_same_path() {
    let path = "src/sample.rs";
    let limits = limit_map(&[(path, ExecMode, 1)]);
    let writes = [
        "        std::fs::write(&script, \"body\").unwrap();",
        "        std::fs::File::create(&script).unwrap();",
        "        std::fs::OpenOptions::new().write(true).open(&script).unwrap();",
    ];
    let stage = "        exec_fixture::stage(&script, None, \"755\");";
    for write in writes {
        let source = sample_source(&[write, stage]);
        let counted = count_one(path, &source);
        assert_eq!(
            count_of(&counted, path, ExecMode),
            1,
            "write {write:?}: {counted:?}"
        );
        assert!(
            violations(&counted, &limits).is_empty(),
            "write {write:?}: {:?}",
            violations(&counted, &limits)
        );

        let over = count_one(path, &sample_source(&[write, stage, stage]));
        assert_eq!(count_of(&over, path, ExecMode), 2, "{over:?}");
        let red = violations(&over, &limits);
        assert_eq!(red.len(), 1, "{red:?}");
        assert!(red[0].contains(ExecMode.id()));
    }

    let const_mode = "        const MODE: &str = \"755\";";
    let stage_const = "        exec_fixture::stage(&script, None, MODE);";
    let with_const = count_one(path, &sample_source(&[const_mode, writes[0], stage_const]));
    assert_eq!(count_of(&with_const, path, ExecMode), 1);

    let multiline_stage = "\
        exec_fixture::stage(
            &script,
            None,
            \"755\",
        );";
    let multiline = count_one(path, &sample_source(&[writes[0], multiline_stage]));
    assert_eq!(count_of(&multiline, path, ExecMode), 1, "{multiline:?}");

    let different_path = count_one(
        path,
        &sample_source(&[
            writes[0],
            "        exec_fixture::stage(&other, None, \"755\");",
        ]),
    );
    assert_eq!(count_of(&different_path, path, ExecMode), 0);

    let different_fn = count_one(
        "tests/sample.rs",
        "\
fn writer() {
    std::fs::write(&script, \"body\").unwrap();
}
fn runner() {
    exec_fixture::stage(&script, None, \"755\");
}
",
    );
    assert_eq!(count_of(&different_fn, "tests/sample.rs", ExecMode), 0);

    let separate_process = count_one(
        path,
        &sample_source(&[
            writes[0],
            "        exec_fixture::stage(&script, Some(\"body\"), \"755\");",
        ]),
    );
    assert_eq!(count_of(&separate_process, path, ExecMode), 0);

    let no_exec_mode = count_one(
        path,
        &sample_source(&[
            writes[0],
            "        exec_fixture::stage(&script, None, \"644\");",
        ]),
    );
    assert_eq!(count_of(&no_exec_mode, path, ExecMode), 0);

    let comment = format!("        // {}", stage.trim());
    let commented = count_one(path, &sample_source(&[writes[0], comment.as_str()]));
    assert_eq!(count_of(&commented, path, ExecMode), 0);
}

#[test]
fn a_file_without_a_limit_turns_red() {
    let source = sample_source(&["        std::fs::copy(&source, &target).unwrap();"]);
    let limits = limit_map(&[("src/other.rs", FsCopy, 1)]);
    let red = violations(&count_one("src/new.rs", &source), &limits);
    assert_eq!(red.len(), 1, "{red:?}");
    assert!(red[0].contains("src/new.rs"), "{}", red[0]);
    assert!(red[0].contains("no limit"), "{}", red[0]);

    let green = violations(&count_one("src/other.rs", &source), &limits);
    assert!(green.is_empty(), "{green:?}");
}

#[test]
fn r3_and_r4_count_test_code_only() {
    let source = "\
fn production() {
    std::fs::copy(&source, &target).unwrap();
    std::fs::set_permissions(&path, Permissions::from_mode(0o755)).unwrap();
    let card = render_status_card(&config);
    unsafe { std::env::set_var(\"KEY\", \"value\") };
    let previous = std::panic::take_hook();
}
#[cfg(test)]
mod tests {
    fn helper() {
        std::fs::copy(&source, &target).unwrap();
        std::fs::set_permissions(&path, Permissions::from_mode(0o755)).unwrap();
        let card = render_status_card(&config);
    }
}
";
    let counts = count_one("src/sample.rs", source);
    for rule in [ExecMode, FsCopy, TuiGlobal] {
        assert_eq!(count_of(&counts, "src/sample.rs", rule), 1, "{rule:?}");
    }
    for rule in [PanicHook, Env] {
        assert_eq!(count_of(&counts, "src/sample.rs", rule), 1, "{rule:?}");
    }
    let in_tests = count_one("tests/sample.rs", source);
    assert_eq!(count_of(&in_tests, "tests/sample.rs", FsCopy), 2);

    let install = "\
fn production() {
    let _guard = RuntimeEnvironmentGuard::install(pack.as_ref());
}
#[cfg(test)]
mod tests {
    fn helper() {
        let _guard = RuntimeEnvironmentGuard::install(Some(&pack)).unwrap();
    }
}
";
    assert_eq!(
        count_of(&count_one("src/sample.rs", install), "src/sample.rs", Env),
        1
    );
}

#[test]
fn cfg_all_test_blocks_count_as_test_code() {
    let source = "\
fn production() {}
#[cfg(all(test, unix))]
mod tests {
    fn helper() {
        std::fs::copy(&source, &target).unwrap();
    }
}
";
    let tree = tree_of(&[("src/sample.rs", source)]);
    let limits = limit_map(&[]);

    let (with, _) = count_tree(&tree, FULL);
    assert_eq!(count_of(&with, "src/sample.rs", FsCopy), 1);
    assert_eq!(violations(&with, &limits).len(), 1);

    let without_addition = Boundary {
        cfg_all_test: false,
        ..FULL
    };
    let (without, _) = count_tree(&tree, without_addition);
    assert_eq!(count_of(&without, "src/sample.rs", FsCopy), 0);
    assert!(violations(&without, &limits).is_empty());

    assert!(is_cfg_all_test("#[cfg(all(unix, test))]"));
    assert!(!is_cfg_all_test("#[cfg(all(unix, not(test)))]"));
    assert!(!is_cfg_all_test("#[cfg(any(test, feature = \"x\"))]"));
}

#[test]
fn files_declared_under_cfg_test_count_as_test_code() {
    let copy = "    std::fs::copy(&source, &target).unwrap();\n";
    let lib = "\
mod production;
#[cfg(test)]
mod helper_tests;
#[cfg(test)]
#[path = \"elsewhere/renamed_tests.rs\"]
mod renamed;
#[cfg(test)]
mod tests {
    include!(\"included/body.rs\");
}
#[cfg(test)]
mod missing_tests;
";
    let nested = "\
fn production() {}
#[cfg(test)]
mod cases {
    #[path = \"pathed.rs\"]
    mod pathed;
    mod plain;
}
";
    let tree = tree_of(&[
        ("src/lib.rs", lib),
        ("src/production.rs", copy),
        ("src/helper_tests.rs", &format!("mod deeper;\n{copy}")),
        ("src/helper_tests/deeper.rs", copy),
        ("src/elsewhere/renamed_tests.rs", copy),
        (
            "src/included/body.rs",
            &format!("include!(\"inner.rs\");\n{copy}"),
        ),
        ("src/included/inner.rs", copy),
        ("src/nested.rs", nested),
        ("src/nested/cases/pathed.rs", copy),
        ("src/nested/cases/plain.rs", copy),
    ]);
    let declared = [
        "src/helper_tests.rs",
        "src/helper_tests/deeper.rs",
        "src/elsewhere/renamed_tests.rs",
        "src/included/body.rs",
        "src/included/inner.rs",
        "src/nested/cases/pathed.rs",
        "src/nested/cases/plain.rs",
    ];

    let (with, unresolved) = count_tree(&tree, FULL);
    for path in declared {
        assert_eq!(count_of(&with, path, FsCopy), 1, "{path}");
    }
    assert_eq!(count_of(&with, "src/production.rs", FsCopy), 0);
    assert_eq!(
        unresolved,
        BTreeSet::from(["src/lib.rs:12: mod missing_tests;".to_string()])
    );
    assert_eq!(violations(&with, &limit_map(&[])).len(), declared.len());

    let without_addition = Boundary {
        declared_files: false,
        ..FULL
    };
    let (without, _) = count_tree(&tree, without_addition);
    for path in declared {
        assert_eq!(count_of(&without, path, FsCopy), 0, "{path}");
    }
    assert!(violations(&without, &limit_map(&[])).is_empty());
}

fn sample_source(lines_in_test: &[&str]) -> String {
    let mut source =
        String::from("fn production() {}\n#[cfg(test)]\nmod tests {\n    fn helper() {\n");
    for line in lines_in_test {
        source.push_str(line);
        source.push('\n');
    }
    source.push_str("    }\n}\n");
    source
}

fn count_one(path: &str, text: &str) -> Counts {
    count_tree(&tree_of(&[(path, text)]), FULL).0
}

fn count_of(counts: &Counts, path: &str, rule: Rule) -> usize {
    counts.get(&(path.to_string(), rule)).copied().unwrap_or(0)
}

fn tree_of(files: &[(&str, &str)]) -> BTreeMap<String, String> {
    files
        .iter()
        .map(|(path, text)| (path.to_string(), text.to_string()))
        .collect()
}

fn limit_map(limits: &[(&str, Rule, usize)]) -> BTreeMap<(String, Rule), usize> {
    limits
        .iter()
        .map(|(path, rule, limit)| ((path.to_string(), *rule), *limit))
        .collect()
}

fn violations(counts: &Counts, limits: &BTreeMap<(String, Rule), usize>) -> Vec<String> {
    let mut out = Vec::new();
    for ((path, rule), current) in counts {
        let fix = rule.fix();
        let tail = "Or land a change that removes such lines and lowers this limit in tests/test_isolation_guardrails.rs. Never raise a limit to admit growth.";
        match limits.get(&(path.clone(), *rule)) {
            Some(limit) if current <= limit => {}
            Some(limit) => out.push(format!(
                "{path}: {} has {current} lines, over its limit of {limit} by {}. {fix} {tail}",
                rule.id(),
                current - limit
            )),
            None => out.push(format!(
                "{path}: {} has {current} lines, and this file has no limit (limit of 0, over by {current}). {fix} {tail}",
                rule.id()
            )),
        }
    }
    out
}

/// Every Rust source in `src/` and `tests/`, by repository-relative path,
/// except this file.
fn repository_tree() -> BTreeMap<String, String> {
    let mut tree = BTreeMap::new();
    for root in ["src", "tests"] {
        for path in rust_source_files(Path::new(root)) {
            let rel = path.to_string_lossy().replace('\\', "/");
            if rel == THIS_FILE {
                continue;
            }
            let text = std::fs::read_to_string(&path)
                .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()));
            tree.insert(rel, text);
        }
    }
    tree
}

fn count_tree(tree: &BTreeMap<String, String>, boundary: Boundary) -> (Counts, BTreeSet<String>) {
    let (declared, unresolved) = if boundary.declared_files {
        declared_test_files(tree, boundary)
    } else {
        (BTreeSet::new(), BTreeSet::new())
    };
    let exec_mode = regex::Regex::new(r"0o[0-7]?[157][0-7][0-7]").unwrap();
    let mut counts = Counts::new();
    for (path, text) in tree {
        let whole_file = path.starts_with("tests/") || declared.contains(path);
        let lines: Vec<(&str, bool)> = boundary_lines(text, boundary)
            .into_iter()
            .map(|(line, class)| (line, whole_file || class == RustLineClass::Test))
            .collect();
        let findings = analyze_file(text, &lines, &exec_mode);
        for (index, (line, test_code)) in lines.iter().enumerate() {
            if line.trim_start().starts_with("//") {
                continue;
            }
            for rule in Rule::ALL {
                let matched = rule.matches(line, *test_code, &exec_mode)
                    || (*test_code
                        && rule == ExecMode
                        && findings.extra_exec_mode_lines.contains(&index));
                if matched {
                    *counts.entry((path.clone(), rule)).or_default() += 1;
                }
            }
        }
    }
    (counts, unresolved)
}

/// `classified_rust_lines`, with a `#[cfg(all(test, ...))]` line read as
/// `#[cfg(test)]` when the boundary asks for it. The copied function is not
/// changed; the line is rewritten before it sees it.
fn boundary_lines(text: &str, boundary: Boundary) -> Vec<(&str, RustLineClass)> {
    let rewritten: String = text
        .lines()
        .map(|line| {
            if boundary.cfg_all_test && is_cfg_all_test(line.trim()) {
                let indent = &line[..line.len() - line.trim_start().len()];
                format!("{indent}#[cfg(test)]\n")
            } else {
                format!("{line}\n")
            }
        })
        .collect();
    let classes: Vec<RustLineClass> = classified_rust_lines(&rewritten)
        .into_iter()
        .map(|(_, class)| class)
        .collect();
    text.lines().zip(classes).collect()
}

fn is_cfg_all_test(trimmed: &str) -> bool {
    trimmed
        .strip_prefix("#[cfg(all(")
        .and_then(|rest| rest.strip_suffix("))]"))
        .is_some_and(|args| args.split(',').any(|arg| arg.trim() == "test"))
}

/// Lines that R3 catches beyond the ordinary per-line literal match: uses of
/// an exec-mode constant, and stage chmod calls paired with an in-process
/// write to the same path expression in the same test function.
#[derive(Debug, Default)]
struct FileFindings {
    extra_exec_mode_lines: BTreeSet<usize>,
}

fn analyze_file(text: &str, lines: &[(&str, bool)], exec_mode: &regex::Regex) -> FileFindings {
    let mut findings = FileFindings::default();
    let (consts, definitions) = exec_mode_constants(lines, exec_mode);
    note_exec_mode_constant_uses(lines, &consts, &definitions, &mut findings);
    if !lines.iter().any(|(_, test_code)| *test_code) {
        return findings;
    }
    let masked = mask_source(text, true);
    let comment_free = mask_source(text, false);
    note_same_fn_stage_writes(text, &masked, &comment_free, lines, &consts, &mut findings);
    findings
}

fn exec_mode_constants(
    lines: &[(&str, bool)],
    exec_mode: &regex::Regex,
) -> (BTreeSet<String>, BTreeSet<usize>) {
    let mut names = BTreeSet::new();
    let mut definitions = BTreeSet::new();
    for (index, (line, test_code)) in lines.iter().enumerate() {
        if !*test_code || line.trim_start().starts_with("//") {
            continue;
        }
        let Some(name) = const_or_static_name(line) else {
            continue;
        };
        if exec_mode.is_match(line) || contains_exec_mode_string(line) {
            names.insert(name.to_string());
            definitions.insert(index);
        }
    }
    (names, definitions)
}

fn const_or_static_name(line: &str) -> Option<&str> {
    let bytes = line.as_bytes();
    for keyword in ["const", "static"] {
        let pattern = keyword.as_bytes();
        let mut i = 0;
        while i + pattern.len() <= bytes.len() {
            if &bytes[i..i + pattern.len()] == pattern && (i == 0 || !is_ident_byte(bytes[i - 1])) {
                let mut j = i + pattern.len();
                if j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    let start = j;
                    while j < bytes.len() && is_ident_byte(bytes[j]) {
                        j += 1;
                    }
                    if j > start {
                        let mut k = j;
                        while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                            k += 1;
                        }
                        if k < bytes.len() && bytes[k] == b':' {
                            return Some(&line[start..j]);
                        }
                    }
                }
            }
            i += 1;
        }
    }
    None
}

fn contains_exec_mode_string(line: &str) -> bool {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            let start = i + 1;
            let mut j = start;
            while j < bytes.len() && bytes[j] != b'"' {
                if bytes[j] == b'\\' {
                    j += 1;
                }
                j += 1;
            }
            if j < bytes.len() {
                if is_exec_mode_digits(&line[start..j]) {
                    return true;
                }
                i = j + 1;
                continue;
            }
            break;
        }
        i += 1;
    }
    false
}

/// The same set of modes as `0o[0-7]?[157][0-7][0-7]`, for text without `0o`.
fn is_exec_mode_digits(text: &str) -> bool {
    let digits = text.strip_prefix("0o").unwrap_or(text);
    let bytes = digits.as_bytes();
    if bytes.len() != 3 && bytes.len() != 4 {
        return false;
    }
    if !bytes.iter().all(|byte| (b'0'..=b'7').contains(byte)) {
        return false;
    }
    let owner = if bytes.len() == 4 { bytes[1] } else { bytes[0] };
    matches!(owner, b'1' | b'5' | b'7')
}

fn note_exec_mode_constant_uses(
    lines: &[(&str, bool)],
    consts: &BTreeSet<String>,
    definitions: &BTreeSet<usize>,
    findings: &mut FileFindings,
) {
    if consts.is_empty() {
        return;
    }
    for (index, (line, test_code)) in lines.iter().enumerate() {
        if !*test_code
            || definitions.contains(&index)
            || line.trim_start().starts_with("//")
            || !["set_mode", "from_mode", "set_permissions"]
                .iter()
                .any(|name| line.contains(name))
        {
            continue;
        }
        if consts.iter().any(|name| contains_identifier(line, name)) {
            findings.extra_exec_mode_lines.insert(index);
        }
    }
}

fn contains_identifier(line: &str, name: &str) -> bool {
    line.match_indices(name).any(|(at, _)| {
        let before = line[..at].chars().next_back();
        let after = line[at + name.len()..].chars().next();
        !before.is_some_and(is_ident_char) && !after.is_some_and(is_ident_char)
    })
}

fn is_ident_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Replaces comments with spaces and, when asked, string/char literals with
/// non-whitespace placeholders while keeping every byte offset and newline in
/// place.
fn mask_source(text: &str, blank_literals: bool) -> String {
    let bytes = text.as_bytes();
    let mut out = bytes.to_vec();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            let mut j = i;
            while j < bytes.len() && bytes[j] != b'\n' {
                out[j] = b' ';
                j += 1;
            }
            i = j;
            continue;
        }
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            let mut depth = 1usize;
            let mut j = i + 2;
            while j < bytes.len() && depth > 0 {
                if j + 1 < bytes.len() && bytes[j] == b'/' && bytes[j + 1] == b'*' {
                    depth += 1;
                    j += 2;
                } else if j + 1 < bytes.len() && bytes[j] == b'*' && bytes[j + 1] == b'/' {
                    depth -= 1;
                    j += 2;
                } else {
                    j += 1;
                }
            }
            let end = j.min(bytes.len());
            for byte in &mut out[i..end] {
                if *byte != b'\n' {
                    *byte = b' ';
                }
            }
            i = end;
            continue;
        }
        if let Some(end) = literal_end(text, i) {
            if blank_literals {
                for byte in &mut out[i..end] {
                    if *byte != b'\n' {
                        *byte = b'x';
                    }
                }
            }
            i = end;
            continue;
        }
        i += 1;
    }
    String::from_utf8(out).expect("masked source remains valid UTF-8")
}

fn literal_end(text: &str, i: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let byte = *bytes.get(i)?;
    let raw_start = if byte == b'r'
        && bytes
            .get(i + 1)
            .is_some_and(|next| *next == b'"' || *next == b'#')
    {
        Some(i + 1)
    } else if byte == b'b'
        && bytes.get(i + 1) == Some(&b'r')
        && bytes
            .get(i + 2)
            .is_some_and(|next| *next == b'"' || *next == b'#')
    {
        Some(i + 2)
    } else {
        None
    };
    if let Some(mut j) = raw_start {
        let mut hashes = 0usize;
        while j < bytes.len() && bytes[j] == b'#' {
            hashes += 1;
            j += 1;
        }
        if j < bytes.len() && bytes[j] == b'"' {
            j += 1;
            while j < bytes.len() {
                if bytes[j] == b'"' {
                    let mut k = j + 1;
                    let mut matched = 0usize;
                    while matched < hashes && k < bytes.len() && bytes[k] == b'#' {
                        matched += 1;
                        k += 1;
                    }
                    if matched == hashes {
                        return Some(k);
                    }
                }
                j += 1;
            }
            return Some(bytes.len());
        }
    }
    if byte == b'"' || (byte == b'b' && bytes.get(i + 1) == Some(&b'"')) {
        let mut j = if byte == b'b' { i + 2 } else { i + 1 };
        while j < bytes.len() {
            if bytes[j] == b'\\' {
                j += 2;
                continue;
            }
            if bytes[j] == b'"' {
                return Some(j + 1);
            }
            j += 1;
        }
        return Some(bytes.len());
    }
    if byte == b'\'' || (byte == b'b' && bytes.get(i + 1) == Some(&b'\'')) {
        let quote = if byte == b'b' { i + 1 } else { i };
        return char_literal_end(bytes, quote);
    }
    None
}

fn char_literal_end(bytes: &[u8], quote: usize) -> Option<usize> {
    let mut j = quote + 1;
    if j >= bytes.len() {
        return None;
    }
    if bytes[j] == b'\\' {
        j += 1;
        if j >= bytes.len() {
            return None;
        }
        if bytes[j] == b'u' && bytes.get(j + 1) == Some(&b'{') {
            j += 2;
            while j < bytes.len() && bytes[j] != b'}' {
                j += 1;
            }
            if j < bytes.len() {
                j += 1;
            }
        } else if bytes[j] == b'x' {
            j = (j + 3).min(bytes.len());
        } else {
            j += 1;
        }
        if bytes.get(j) == Some(&b'\'') {
            Some(j + 1)
        } else {
            None
        }
    } else {
        let char_len = match bytes[j] {
            0x00..=0x7f => 1,
            0xc0..=0xdf => 2,
            0xe0..=0xef => 3,
            _ => 4,
        };
        j += char_len;
        if bytes.get(j) == Some(&b'\'') {
            Some(j + 1)
        } else {
            None
        }
    }
}

fn fn_bodies(masked: &str) -> Vec<(usize, usize)> {
    let bytes = masked.as_bytes();
    let mut bodies = Vec::new();
    for (at, _) in masked.match_indices("fn") {
        let before_ok = at == 0 || !is_ident_byte(bytes[at - 1]);
        let after_ok = bytes
            .get(at + 2)
            .is_some_and(|byte| byte.is_ascii_whitespace());
        if !before_ok || !after_ok {
            continue;
        }
        let mut i = at + 2;
        let mut paren = 0i32;
        let mut bracket = 0i32;
        let mut open = None;
        while i < bytes.len() {
            match bytes[i] {
                b'(' => paren += 1,
                b')' => paren -= 1,
                b'[' => bracket += 1,
                b']' => bracket -= 1,
                b';' if paren == 0 && bracket == 0 => break,
                b'{' if paren == 0 && bracket == 0 => {
                    open = Some(i);
                    break;
                }
                _ => {}
            }
            i += 1;
        }
        let Some(open) = open else {
            continue;
        };
        let mut depth = 0i32;
        let mut close = None;
        for (j, byte) in bytes.iter().enumerate().skip(open) {
            if *byte == b'{' {
                depth += 1;
            } else if *byte == b'}' {
                depth -= 1;
                if depth == 0 {
                    close = Some(j);
                    break;
                }
            }
        }
        if let Some(close) = close {
            bodies.push((open, close));
        }
    }
    bodies
}

fn enclosing_fn(bodies: &[(usize, usize)], pos: usize) -> Option<(usize, usize)> {
    bodies
        .iter()
        .copied()
        .filter(|(open, close)| *open < pos && pos < *close)
        .min_by_key(|(open, close)| close - open)
}

fn note_same_fn_stage_writes(
    text: &str,
    masked: &str,
    comment_free: &str,
    lines: &[(&str, bool)],
    consts: &BTreeSet<String>,
    findings: &mut FileFindings,
) {
    let starts = line_starts(text);
    let bodies = fn_bodies(masked);
    let writes = collect_in_process_writes(masked, comment_free, lines, &starts);
    if writes.is_empty() {
        return;
    }
    for_each_call(masked, "stage", true, |at, open, close| {
        let args = call_args(masked, open, close);
        if args.len() != 3 || masked[args[1].0..args[1].1].trim() != "None" {
            return;
        }
        let mode = comment_free[args[2].0..args[2].1].trim();
        if !is_exec_mode_arg(mode, consts) {
            return;
        }
        let line = line_of(&starts, at);
        if !lines.get(line).is_some_and(|(_, test_code)| *test_code) {
            return;
        }
        let Some(body) = enclosing_fn(&bodies, at) else {
            return;
        };
        let path = normalize_path_expr(&comment_free[args[0].0..args[0].1]);
        let paired = writes
            .iter()
            .any(|write| write.path == path && enclosing_fn(&bodies, write.pos) == Some(body));
        if paired {
            findings.extra_exec_mode_lines.insert(line);
        }
    });
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InProcessWrite {
    pos: usize,
    path: String,
}

fn collect_in_process_writes(
    masked: &str,
    comment_free: &str,
    lines: &[(&str, bool)],
    starts: &[usize],
) -> Vec<InProcessWrite> {
    let mut writes = Vec::new();
    for token in ["fs::write", "File::create"] {
        for_each_call(masked, token, false, |at, open, close| {
            let line = line_of(starts, at);
            if !lines.get(line).is_some_and(|(_, test_code)| *test_code) {
                return;
            }
            let args = call_args(masked, open, close);
            let Some((start, end)) = args.first().copied() else {
                return;
            };
            let path = normalize_path_expr(&comment_free[start..end]);
            if !path.is_empty() {
                writes.push(InProcessWrite { pos: at, path });
            }
        });
    }
    let bytes = masked.as_bytes();
    for token in ["OpenOptions::new", "File::options"] {
        for (at, _) in masked.match_indices(token) {
            if token_boundary_breaks(masked, at, token.len(), false) {
                continue;
            }
            let Some((open, close)) = call_after_token(masked, at, token.len()) else {
                continue;
            };
            if !masked[open + 1..close].trim().is_empty() {
                continue;
            }
            let line = line_of(starts, at);
            if !lines.get(line).is_some_and(|(_, test_code)| *test_code) {
                continue;
            }
            let mut limit = close + 1;
            while limit < bytes.len() && bytes[limit] != b';' && bytes[limit] != b'}' {
                limit += 1;
            }
            let chain = &masked[close + 1..limit];
            if !chain_has_write_true(chain) {
                continue;
            }
            let mut search = 0;
            while let Some(offset) = chain[search..].find(".open") {
                let open_at = search + offset + ".open".len();
                let paren = skip_whitespace(chain.as_bytes(), open_at);
                if chain.as_bytes().get(paren) == Some(&b'(') {
                    let global_open = close + 1 + paren;
                    if let Some(global_close) = matching_paren(masked, global_open) {
                        let args = call_args(masked, global_open, global_close);
                        if let Some((start, end)) = args.first().copied() {
                            let path = normalize_path_expr(&comment_free[start..end]);
                            if !path.is_empty() {
                                writes.push(InProcessWrite { pos: at, path });
                            }
                        }
                        break;
                    }
                }
                search = open_at;
            }
        }
    }
    writes
}

fn chain_has_write_true(chain: &str) -> bool {
    let bytes = chain.as_bytes();
    for (at, _) in chain.match_indices(".write") {
        let mut i = skip_whitespace(bytes, at + ".write".len());
        if bytes.get(i) != Some(&b'(') {
            continue;
        }
        i = skip_whitespace(bytes, i + 1);
        if !chain[i..].starts_with("true") {
            continue;
        }
        i += 4;
        i = skip_whitespace(bytes, i);
        if bytes.get(i) == Some(&b')') {
            return true;
        }
    }
    false
}

fn token_boundary_breaks(masked: &str, at: usize, len: usize, reject_dot: bool) -> bool {
    let bytes = masked.as_bytes();
    let before = at
        .checked_sub(1)
        .and_then(|index| bytes.get(index))
        .copied();
    let after = bytes.get(at + len).copied();
    let before_breaks =
        before.is_some_and(|byte| is_ident_byte(byte) || (reject_dot && byte == b'.'));
    let after_breaks = after.is_some_and(is_ident_byte);
    before_breaks || after_breaks
}

fn for_each_call<F>(masked: &str, token: &str, reject_dot_before: bool, mut visit: F)
where
    F: FnMut(usize, usize, usize),
{
    for (at, _) in masked.match_indices(token) {
        if token_boundary_breaks(masked, at, token.len(), reject_dot_before) {
            continue;
        }
        let Some((open, close)) = call_after_token(masked, at, token.len()) else {
            continue;
        };
        visit(at, open, close);
    }
}

fn call_after_token(masked: &str, at: usize, token_len: usize) -> Option<(usize, usize)> {
    let bytes = masked.as_bytes();
    let open = skip_whitespace(bytes, at + token_len);
    if bytes.get(open) != Some(&b'(') {
        return None;
    }
    let close = matching_paren(masked, open)?;
    Some((open, close))
}

fn skip_whitespace(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

fn matching_paren(masked: &str, open: usize) -> Option<usize> {
    let mut depth = 0i32;
    for (i, byte) in masked.as_bytes().iter().enumerate().skip(open) {
        if *byte == b'(' {
            depth += 1;
        } else if *byte == b')' {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
    }
    None
}

fn call_args(masked: &str, open: usize, close: usize) -> Vec<(usize, usize)> {
    let bytes = masked.as_bytes();
    let mut args = Vec::new();
    let mut start = open + 1;
    let mut paren = 0i32;
    let mut bracket = 0i32;
    let mut brace = 0i32;
    for (i, byte) in bytes.iter().enumerate().take(close).skip(open + 1) {
        match byte {
            b'(' => paren += 1,
            b')' => paren -= 1,
            b'[' => bracket += 1,
            b']' => bracket -= 1,
            b'{' => brace += 1,
            b'}' => brace -= 1,
            b',' if paren == 0 && bracket == 0 && brace == 0 => {
                args.push((start, i));
                start = i + 1;
            }
            _ => {}
        }
    }
    if start < close || !args.is_empty() {
        args.push((start, close));
    }
    if args.len() > 1
        && let Some((start, end)) = args.last().copied()
        && masked[start..end].trim().is_empty()
    {
        args.pop();
    }
    args
}

fn is_exec_mode_arg(arg: &str, consts: &BTreeSet<String>) -> bool {
    let trimmed = arg.trim();
    if let Some(inner) = trimmed.strip_prefix('&') {
        let candidate = inner.trim();
        return string_content(candidate).is_some_and(is_exec_mode_digits)
            || (is_identifier(candidate) && consts.contains(candidate));
    }
    string_content(trimmed).is_some_and(is_exec_mode_digits)
        || (is_identifier(trimmed) && consts.contains(trimmed))
}

fn string_content(arg: &str) -> Option<&str> {
    arg.strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .or_else(|| {
            arg.strip_prefix("r\"")
                .and_then(|rest| rest.strip_suffix('"'))
        })
}

fn is_identifier(text: &str) -> bool {
    let mut chars = text.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn normalize_path_expr(raw: &str) -> String {
    let mut trimmed = raw.trim();
    loop {
        let Some(rest) = trimmed.strip_prefix('&') else {
            break;
        };
        trimmed = rest.trim_start();
        if let Some(rest) = trimmed.strip_prefix("mut")
            && rest.starts_with(char::is_whitespace)
        {
            trimmed = rest.trim_start();
        }
    }
    if let Some(rest) = trimmed.strip_suffix(".as_path()") {
        trimmed = rest.trim_end();
    }
    let mut out = String::new();
    let mut in_string = false;
    let mut escaped = false;
    for ch in trimmed.chars() {
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
        } else if ch == '"' {
            in_string = true;
            out.push(ch);
        } else if !ch.is_whitespace() {
            out.push(ch);
        }
    }
    out
}

fn line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (index, byte) in text.bytes().enumerate() {
        if byte == b'\n' {
            starts.push(index + 1);
        }
    }
    starts
}

fn line_of(starts: &[usize], pos: usize) -> usize {
    starts
        .partition_point(|start| *start <= pos)
        .saturating_sub(1)
}

/// Files in `src/` that are test code as a whole: declared by a module item
/// under a cfg(test) attribute, inside a cfg(test) inline module, or inside a
/// file that is itself test code; and files `include!`d from there. Returns
/// them with the forms that name no file in the tree.
fn declared_test_files(
    tree: &BTreeMap<String, String>,
    boundary: Boundary,
) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut declared = BTreeSet::new();
    loop {
        let mut unresolved = BTreeSet::new();
        let mut found = Vec::new();
        for (path, text) in tree.iter().filter(|(path, _)| path.starts_with("src/")) {
            let whole_file = declared.contains(path);
            found.extend(module_targets(
                path,
                text,
                whole_file,
                tree,
                boundary,
                &mut unresolved,
            ));
        }
        let mut added = false;
        for target in found {
            if target.starts_with("src/") {
                added |= declared.insert(target);
            }
        }
        if !added {
            return (declared, unresolved);
        }
    }
}

fn module_targets(
    path: &str,
    text: &str,
    whole_file: bool,
    tree: &BTreeMap<String, String>,
    boundary: Boundary,
    unresolved: &mut BTreeSet<String>,
) -> Vec<String> {
    let parent = parent_dir(path);
    let file_name = path.rsplit('/').next().unwrap_or(path);
    let mod_rs = matches!(file_name, "mod.rs" | "lib.rs" | "main.rs") || parent == "src/bin";
    let module_dir = if mod_rs {
        parent.to_string()
    } else {
        path.trim_end_matches(".rs").to_string()
    };

    let mut out = Vec::new();
    // Inline modules enclosing the line: name, indentation, test code.
    let mut inline: Vec<(String, usize, bool)> = Vec::new();
    let mut attributes: Vec<&str> = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with("//") {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if !trimmed.is_empty() {
            while inline.last().is_some_and(|(_, open, _)| indent <= *open) {
                inline.pop();
            }
        }
        let attributed = attributes.iter().any(|attr| {
            *attr == "#[cfg(test)]" || (boundary.cfg_all_test && is_cfg_all_test(attr))
        });
        let test_code = whole_file || attributed || inline.iter().any(|(_, _, test)| *test);
        let names: Vec<&str> = inline.iter().map(|(name, _, _)| name.as_str()).collect();
        let at = format!("{path}:{}", index + 1);

        if let Some((name, ';')) = module_item(trimmed)
            && test_code
        {
            let candidates = match attributes
                .iter()
                .rev()
                .find_map(|attr| path_attribute(attr))
            {
                Some(relative) => {
                    let base = if mod_rs || names.is_empty() {
                        &parent
                    } else {
                        &module_dir
                    };
                    vec![normalize(&join(base, &names, relative))]
                }
                None => vec![
                    join(&module_dir, &names, &format!("{name}.rs")),
                    join(&module_dir, &names, &format!("{name}/mod.rs")),
                ],
            };
            match candidates
                .into_iter()
                .find(|candidate| tree.contains_key(candidate))
            {
                Some(target) => out.push(target),
                None => {
                    unresolved.insert(format!("{at}: {trimmed}"));
                }
            }
        }
        if trimmed.contains("include!(") {
            let target =
                include_literal(trimmed).map(|relative| normalize(&join(&parent, &[], relative)));
            match target {
                Some(target) if test_code && tree.contains_key(&target) => out.push(target),
                _ => {
                    unresolved.insert(format!("{at}: {trimmed}"));
                }
            }
        }
        if let Some((name, '{')) = module_item(trimmed) {
            inline.push((name.to_string(), indent, test_code));
        }
        if trimmed.starts_with("#[") {
            attributes.push(trimmed);
        } else {
            attributes.clear();
        }
    }
    out
}

/// `mod name;` or `mod name {`, with an optional visibility: the name and the
/// character after it.
fn module_item(trimmed: &str) -> Option<(&str, char)> {
    let mut rest = trimmed;
    if let Some(after) = rest.strip_prefix("pub(") {
        rest = after.split_once(')')?.1;
        if !rest.starts_with(char::is_whitespace) {
            return None;
        }
        rest = rest.trim_start();
    } else if let Some(after) = rest.strip_prefix("pub") {
        if !after.starts_with(char::is_whitespace) {
            return None;
        }
        rest = after.trim_start();
    }
    let after_mod = rest.strip_prefix("mod")?;
    if !after_mod.starts_with(char::is_whitespace) {
        return None;
    }
    let after_mod = after_mod.trim_start();
    let end = after_mod
        .find(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
        .unwrap_or(after_mod.len());
    if end == 0 {
        return None;
    }
    let next = after_mod[end..].trim_start().chars().next()?;
    matches!(next, ';' | '{').then_some((&after_mod[..end], next))
}

fn path_attribute(trimmed: &str) -> Option<&str> {
    let rest = trimmed.strip_prefix("#[path")?.trim_start();
    let rest = rest.strip_prefix('=')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let (value, tail) = rest.split_once('"')?;
    (tail.trim() == "]").then_some(value)
}

fn include_literal(trimmed: &str) -> Option<&str> {
    let rest = trimmed.split_once("include!(")?.1.trim_start();
    let rest = rest.strip_prefix('"')?;
    let (value, tail) = rest.split_once('"')?;
    tail.trim_start().starts_with(')').then_some(value)
}

fn parent_dir(path: &str) -> String {
    path.rsplit_once('/')
        .map(|(parent, _)| parent.to_string())
        .unwrap_or_default()
}

fn join(base: &str, names: &[&str], last: &str) -> String {
    let mut parts = vec![base];
    parts.extend_from_slice(names);
    parts.push(last);
    parts.join("/")
}

fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    parts.join("/")
}

// Copied unchanged from tests/generality_guardrails.rs (not shared, by the
// Issue's scope).

fn rust_source_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    collect_rust_source_files(root, &mut out);
    out.sort();
    out
}

fn collect_rust_source_files(root: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(root)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", root.display()))
        .flatten()
    {
        let path = entry.path();
        if path.is_dir() {
            collect_rust_source_files(&path, out);
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RustLineClass {
    Production,
    Test,
}

fn classified_rust_lines(text: &str) -> Vec<(&str, RustLineClass)> {
    let mut out = Vec::new();
    let mut skip_next_cfg_test_item = false;
    let mut skipping_cfg_test_block = false;
    let mut test_mod_to_eof = false;
    let mut block_depth = 0i32;

    for line in text.lines() {
        let trimmed = line.trim();
        if test_mod_to_eof {
            out.push((line, RustLineClass::Test));
            continue;
        }
        if skipping_cfg_test_block {
            out.push((line, RustLineClass::Test));
            block_depth += brace_delta(line);
            if block_depth <= 0 {
                skipping_cfg_test_block = false;
                block_depth = 0;
            }
            continue;
        }
        if skip_next_cfg_test_item {
            if trimmed.starts_with("#[") {
                out.push((line, RustLineClass::Test));
                continue;
            }
            if trimmed.starts_with("mod tests") {
                out.push((line, RustLineClass::Test));
                test_mod_to_eof = true;
                skip_next_cfg_test_item = false;
                continue;
            }
            out.push((line, RustLineClass::Test));
            let delta = brace_delta(line);
            if delta > 0 {
                skipping_cfg_test_block = true;
                block_depth = delta;
                if block_depth <= 0 {
                    skipping_cfg_test_block = false;
                }
            }
            skip_next_cfg_test_item = false;
            continue;
        }
        if trimmed == "#[cfg(test)]" {
            out.push((line, RustLineClass::Test));
            skip_next_cfg_test_item = true;
            continue;
        }
        out.push((line, RustLineClass::Production));
    }
    out
}

fn brace_delta(line: &str) -> i32 {
    line.chars().fold(0, |depth, ch| match ch {
        '{' => depth + 1,
        '}' => depth - 1,
        _ => depth,
    })
}
