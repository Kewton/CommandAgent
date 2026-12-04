use std::path::Path;

use super::super::{RunSessionOptions, effective_required_path_sources};
use super::{extract_requested_artifact_paths, looks_like_artifact_path};

/// The e-mid instruction the generic pilot recorded (Issue #905, IC-46).
const E_MID_INSTRUCTION: &str = include_str!(
    "../../../../tests/corpus/apps/requested-artifact-code-expressions/fixtures/recorded/instruction.ja.txt"
);

/// Backticked spans that read as code or quoted data, not as file paths.
const CODE_OR_DATA_SPANS: &[&str] = &[
    r#"parse_date("03/04/2026")"#,
    r#""31/12/2026""#,
    "03/04/2026",
    "a/b == c",
    r#"re.compile(r"\d+/\d+")"#,
    "curl http://x/y",
    "GET /api/items",
    "foo(bar/baz)",
    "$HOME/x",
    "*.py",
];

/// Backticked spans that name real paths, existing or still to be created.
const PATH_SPANS: &[&str] = &[
    "dates.py",
    "tests/test_dates.py",
    "src/app/page.tsx",
    "cli/main.py",
    "docs/日本語.md",
];

/// Route segments that may carry brackets as a whole path segment.
const ROUTE_PATH_SPANS: &[&str] = &[
    "src/app/notes/[id]/page.tsx",
    "src/app/(shop)/cart/page.tsx",
    "src/app/docs/[...slug]/page.tsx",
    "src/app/shop/[[...opt]]/page.tsx",
];

/// Brackets outside a whole route segment, or a route segment with a bad
/// name or another code-or-data character, still read as code.
const NOT_ROUTE_SPANS: &[&str] = &[
    "foo(bar/baz)",
    "x[0]/y",
    "f(a)/b.py",
    "src/[id/page.tsx",
    "src/id]/page.tsx",
    "src/(a b)/page.tsx",
    "src/[]/page.tsx",
    "src/()/page.tsx",
    "src/[...]/page.tsx",
    "src/[[...]]/page.tsx",
    "src/[[id]]/page.tsx",
    "src/[..id]/page.tsx",
    "src/[id.x]/page.tsx",
    "src/[$id]/page.tsx",
    "src/{id}/page.tsx",
    "src/[id]/a,b.tsx",
    "src/(shop)/cart/page.tsx?x=1",
    "src/[id]/(a)b/page.tsx",
];

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

#[test]
fn e_mid_instruction_extracts_only_the_named_source_and_test_files() {
    let empty = tempfile::tempdir().unwrap();
    assert_eq!(
        extract_requested_artifact_paths(empty.path(), E_MID_INSTRUCTION),
        vec!["dates.py", "tests/test_dates.py"]
    );

    let workspace = tempfile::tempdir().unwrap();
    write(
        workspace.path(),
        "dates.py",
        "def parse_date(text):\n    pass\n",
    );
    write(workspace.path(), "tests/test_dates.py", "import unittest\n");
    assert_eq!(
        extract_requested_artifact_paths(workspace.path(), E_MID_INSTRUCTION),
        vec!["dates.py", "tests/test_dates.py"]
    );
}

#[test]
fn backticked_code_expressions_and_quoted_data_are_not_inferred() {
    let dir = tempfile::tempdir().unwrap();
    let inferred: Vec<(&str, Vec<String>)> = CODE_OR_DATA_SPANS
        .iter()
        .map(|span| {
            let prompt = format!("Fix the bug shown by `{span}` in the workspace.");
            (*span, extract_requested_artifact_paths(dir.path(), &prompt))
        })
        .filter(|(_, paths)| !paths.is_empty())
        .collect();
    assert!(inferred.is_empty(), "inferred as paths: {inferred:?}");
}

#[test]
fn backticked_route_segments_stay_obligations() {
    let dir = tempfile::tempdir().unwrap();
    for span in ROUTE_PATH_SPANS {
        let prompt = format!("Create the route `{span}` for the list.");
        assert_eq!(
            extract_requested_artifact_paths(dir.path(), &prompt),
            vec![span.to_string()],
            "{span}"
        );
    }
}

#[test]
fn brackets_outside_a_whole_route_segment_are_not_inferred() {
    let dir = tempfile::tempdir().unwrap();
    let shaped: Vec<&str> = NOT_ROUTE_SPANS
        .iter()
        .copied()
        .filter(|span| looks_like_artifact_path(span))
        .collect();
    assert_eq!(shaped, NOT_ROUTE_SPANS);
    let inferred: Vec<(&str, Vec<String>)> = NOT_ROUTE_SPANS
        .iter()
        .map(|span| {
            let prompt = format!("Fix the bug shown by `{span}` in the workspace.");
            (*span, extract_requested_artifact_paths(dir.path(), &prompt))
        })
        .filter(|(_, paths)| !paths.is_empty())
        .collect();
    assert!(inferred.is_empty(), "inferred as paths: {inferred:?}");
}

#[test]
fn code_or_data_spans_pass_the_path_shape_check_alone() {
    // The shape check alone (a `/` or a known extension) takes every one of
    // these spans for a path; the code-or-data rule is what keeps them out.
    let shaped: Vec<&str> = CODE_OR_DATA_SPANS
        .iter()
        .copied()
        .filter(|span| looks_like_artifact_path(span))
        .collect();
    assert_eq!(shaped, CODE_OR_DATA_SPANS);
}

#[test]
fn urls_stay_excluded_from_backticked_inference() {
    let dir = tempfile::tempdir().unwrap();
    let prompt = "See `https://example.com/docs/a.md` and `http://x/y`, then edit `src/lib.rs`.";
    assert_eq!(
        extract_requested_artifact_paths(dir.path(), prompt),
        vec!["src/lib.rs"]
    );
}

#[test]
fn backticked_real_paths_stay_obligations_whether_or_not_they_exist() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "dates.py", "");
    write(dir.path(), "tests/test_dates.py", "");
    for span in PATH_SPANS {
        let prompt = format!("Create or update `{span}`.");
        assert_eq!(
            extract_requested_artifact_paths(dir.path(), &prompt),
            vec![span.to_string()],
            "{span}"
        );
    }
    let new_file = "src/reports/summary_table.rs";
    assert!(!dir.path().join(new_file).exists());
    let prompt = format!("Add a new module `{new_file}` next to `src/app/page.tsx`.");
    assert_eq!(
        extract_requested_artifact_paths(dir.path(), &prompt),
        vec![new_file, "src/app/page.tsx"]
    );
}

#[test]
fn code_expressions_are_dropped_beside_real_paths_on_the_same_line() {
    let dir = tempfile::tempdir().unwrap();
    let prompt =
        "Make `cli/main.py` print `len(rows)/2` and keep `docs/日本語.md`; `1/2` is a ratio.";
    assert_eq!(
        extract_requested_artifact_paths(dir.path(), prompt),
        vec!["cli/main.py", "docs/日本語.md"]
    );
}

#[test]
fn required_final_artifacts_block_keeps_special_character_paths() {
    let dir = tempfile::tempdir().unwrap();
    let prompt = "\
Required final artifacts:
- src/app/notes/[id]/page.tsx
- src/app/(shop)/cart/page.tsx
- `docs/日本語.md`
- 03/04/2026
";
    assert_eq!(
        extract_requested_artifact_paths(dir.path(), prompt),
        vec![
            "src/app/notes/[id]/page.tsx",
            "src/app/(shop)/cart/page.tsx",
            "docs/日本語.md",
            "03/04/2026",
        ]
    );
}

#[test]
fn free_text_inference_does_not_reach_explicit_or_contract_paths() {
    let dir = tempfile::tempdir().unwrap();
    let explicit = vec!["out/report (final).txt".to_string()];
    let contract = vec!["data/[raw]/rows,v2.csv".to_string()];
    let sources = effective_required_path_sources(
        dir.path(),
        &explicit,
        E_MID_INSTRUCTION,
        &contract,
        &RunSessionOptions::default(),
    );
    assert_eq!(sources.explicit_required_paths, explicit);
    assert_eq!(
        sources.prompt_extracted_paths,
        vec!["dates.py", "tests/test_dates.py"]
    );
    assert_eq!(sources.completion_contract_paths, contract);
    assert_eq!(
        sources.effective_required_paths,
        vec![
            "out/report (final).txt",
            "dates.py",
            "tests/test_dates.py",
            "data/[raw]/rows,v2.csv",
        ]
    );
}

#[test]
fn requested_artifact_path_extraction_rejects_escape_and_metadata_paths() {
    let dir = tempfile::tempdir().unwrap();
    let prompt = "\
Required final artifacts:
- ../outside.txt
- /tmp/out.txt
- .anvil/session.json
- target/debug/app
- node_modules/pkg/index.js
- package.json
- src/app/page.tsx
";
    let paths = extract_requested_artifact_paths(dir.path(), prompt);
    assert_eq!(paths, vec!["package.json", "src/app/page.tsx"]);
}

#[test]
fn requested_artifact_path_extraction_rejects_backticked_escape() {
    let dir = tempfile::tempdir().unwrap();
    let prompt = "Create `src/main.rs`, not `../main.rs` or `.anvil/log.json`.";
    let paths = extract_requested_artifact_paths(dir.path(), prompt);
    assert_eq!(paths, vec!["src/main.rs"]);
}

#[test]
#[cfg(unix)]
fn requested_artifact_path_extraction_rejects_symlink_escape() {
    let dir = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink("/tmp", dir.path().join("out")).unwrap();
    let prompt = "\
Required final artifacts:
- out/file.txt
- safe/file.txt
";
    let paths = extract_requested_artifact_paths(dir.path(), prompt);
    assert_eq!(paths, vec!["safe/file.txt"]);
}

/// Slash-separated physics units and math expressions from the issue body:
/// `erg/AA/s/kpc^2`, `10+3J/m/s/kpc2`, and `m/s/s` (Issue #1237).
const PHYSICS_UNIT_SPANS: &[&str] = &[
    "erg/AA/s/kpc^2",
    "10+3J/m/s/kpc2",
    "m/s/s",
    "km/h",
    "kg/m/s",
];

#[test]
fn physics_units_and_math_expressions_extract_no_artifacts() {
    let dir = tempfile::tempdir().unwrap();
    let prompt = "\
The MRT table parser must read the unit columns `erg/AA/s/kpc^2` and
`10+3J/m/s/kpc2` and also `m/s/s` without crashing.";
    assert!(
        extract_requested_artifact_paths(dir.path(), prompt).is_empty(),
        "{:?}",
        extract_requested_artifact_paths(dir.path(), prompt)
    );
}

#[test]
fn physics_units_stay_excluded_beside_an_explicit_instruction() {
    // A line that both instructs and carries a unit must not promote the unit.
    let dir = tempfile::tempdir().unwrap();
    for span in PHYSICS_UNIT_SPANS {
        let prompt = format!("Create the parser documented as `{span}` now.");
        assert!(
            extract_requested_artifact_paths(dir.path(), &prompt).is_empty(),
            "{span}"
        );
    }
}

#[test]
fn prose_mentions_without_an_instruction_are_not_obligations() {
    let dir = tempfile::tempdir().unwrap();
    let prompt = "\
This failure was first reported against `docs/requirements.txt`, which is
background only. The legacy config `legacy/setup.cfg` is mentioned for context.
The bug is in `sphinx/domains/python.py`; the parser there is wrong.";
    assert!(extract_requested_artifact_paths(dir.path(), prompt).is_empty());
}

#[test]
fn fenced_and_quoted_paths_are_not_obligations() {
    let dir = tempfile::tempdir().unwrap();
    let prompt = "\
Write the summary to `out/final.md`.

```text
create `out/fenced.md`
```

> create `out/quoted.md`

See `out/log.txt` for the previous run's log.";
    assert_eq!(
        extract_requested_artifact_paths(dir.path(), prompt),
        vec!["out/final.md"]
    );
}

#[test]
fn required_block_after_a_closed_fence_still_declares_the_path() {
    let dir = tempfile::tempdir().unwrap();
    let prompt = "\
Example:
```python
print(1)
```

Required final artifacts:
- src/app/page.tsx";
    assert_eq!(
        extract_requested_artifact_paths(dir.path(), prompt),
        vec!["src/app/page.tsx"]
    );
}

#[test]
fn required_block_after_an_unclosed_fence_still_declares_the_path() {
    // A goal with a broken fence must not swallow the declaration the host
    // appends after it (B1).
    let dir = tempfile::tempdir().unwrap();
    let prompt = "\
Example:
```python
print(1)

Required final artifacts:
- src/app/page.tsx";
    assert_eq!(
        extract_requested_artifact_paths(dir.path(), prompt),
        vec!["src/app/page.tsx"]
    );
}

#[test]
fn required_block_after_a_single_line_fence_still_declares_the_path() {
    // ```npm test``` opens and closes on one line; it must not flip the fence
    // state (B1).
    let dir = tempfile::tempdir().unwrap();
    let prompt = "\
```npm test```

Required final artifacts:
- src/app/page.tsx";
    assert_eq!(
        extract_requested_artifact_paths(dir.path(), prompt),
        vec!["src/app/page.tsx"]
    );
}

#[test]
fn colon_instruction_line_carries_into_its_bullet_list() {
    let dir = tempfile::tempdir().unwrap();
    for (prompt, expected) in [
        (
            "Create the following files:\n- `docs/a.md`\n- `docs/b.md`",
            vec!["docs/a.md", "docs/b.md"],
        ),
        (
            "以下のファイルを作成してください：\n- `docs/a.md`\n- `docs/b.md`",
            vec!["docs/a.md", "docs/b.md"],
        ),
        (
            "Deliverables:\n- `out/report.json`",
            vec!["out/report.json"],
        ),
        (
            "Create the files:\n* `docs/a.md`\n* `docs/b.md`",
            vec!["docs/a.md", "docs/b.md"],
        ),
    ] {
        let expected: Vec<String> = expected.into_iter().map(str::to_string).collect();
        assert_eq!(
            extract_requested_artifact_paths(dir.path(), prompt),
            expected,
            "{prompt}"
        );
    }
}

#[test]
fn colon_list_carry_over_stops_at_a_blank_line_and_keeps_units_out() {
    let dir = tempfile::tempdir().unwrap();
    let prompt = "\
Create the following files:
- `docs/a.md`
- `m/s/s`

See `docs/requirements.txt` for context.";
    assert_eq!(
        extract_requested_artifact_paths(dir.path(), prompt),
        vec!["docs/a.md"]
    );
}

#[test]
fn colon_list_carry_over_stops_at_a_non_list_line() {
    let dir = tempfile::tempdir().unwrap();
    let prompt = "\
Create the following files:
- `docs/a.md`
This prose mentions `docs/requirements.txt` for background.";
    assert_eq!(
        extract_requested_artifact_paths(dir.path(), prompt),
        vec!["docs/a.md"]
    );
}

#[test]
fn generic_noun_headings_do_not_start_a_carry_over() {
    // A bug report's non-instruction headings must not turn their lists into
    // obligations (B2). None of these headings states a create/output verb.
    let dir = tempfile::tempdir().unwrap();
    for prompt in [
        "Relevant files:\n- `docs/a.md`",
        "関連ファイル：\n- `docs/a.md`",
        "Files changed:\n- `src/x.rs`",
        "Files involved:\n- `docs/a.md`",
        "See the following files:\n- `docs/a.md`",
        "Error output:\n- `docs/a.md`",
        "Test results:\n- `docs/a.md`",
        "The bug appears in these files:\n- `docs/requirements.txt`",
        "Artifacts:\n- `docs/a.md`",
        "Results:\n- `docs/a.md`",
    ] {
        assert!(
            extract_requested_artifact_paths(dir.path(), prompt).is_empty(),
            "{prompt}"
        );
    }
}

#[test]
fn generic_noun_heading_still_carries_when_the_line_instructs() {
    // The same nouns carry the instruction when the heading itself states a
    // create/output verb.
    let dir = tempfile::tempdir().unwrap();
    for (prompt, expected) in [
        (
            "Create these files:\n- `docs/a.md`\n- `docs/b.md`",
            vec!["docs/a.md", "docs/b.md"],
        ),
        (
            "Write the outputs:\n- `out/report.json`",
            vec!["out/report.json"],
        ),
        (
            "関連ファイルを作成してください：\n- `docs/a.md`",
            vec!["docs/a.md"],
        ),
    ] {
        let expected: Vec<String> = expected.into_iter().map(str::to_string).collect();
        assert_eq!(
            extract_requested_artifact_paths(dir.path(), prompt),
            expected,
            "{prompt}"
        );
    }
}

#[test]
fn unambiguous_deliverable_heading_carries_without_a_verb() {
    let dir = tempfile::tempdir().unwrap();
    for (prompt, expected) in [
        (
            "Deliverables:\n- `out/report.json`",
            vec!["out/report.json"],
        ),
        ("成果物：\n- `out/report.json`", vec!["out/report.json"]),
        ("提出物：\n- `out/report.json`", vec!["out/report.json"]),
    ] {
        let expected: Vec<String> = expected.into_iter().map(str::to_string).collect();
        assert_eq!(
            extract_requested_artifact_paths(dir.path(), prompt),
            expected,
            "{prompt}"
        );
    }
}

#[test]
fn explicit_english_and_japanese_instructions_stay_obligations() {
    let dir = tempfile::tempdir().unwrap();
    for (prompt, expected) in [
        ("Write the summary to `docs/summary.md`.", "docs/summary.md"),
        ("`docs/summary.md` を作る", "docs/summary.md"),
        ("`out/report.json` に書く", "out/report.json"),
        ("`out/result.csv` へ出力する", "out/result.csv"),
        ("Save the rows in `out/data.csv`.", "out/data.csv"),
        ("Generate `out/report.json` for the run.", "out/report.json"),
    ] {
        assert_eq!(
            extract_requested_artifact_paths(dir.path(), prompt),
            vec![expected.to_string()],
            "{prompt}"
        );
    }
}

#[test]
fn existing_files_stay_obligations_even_without_an_instruction() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "dates.py", "");
    write(dir.path(), "tests/test_dates.py", "");
    let prompt = "\
`dates.py` の docstring に書かれた仕様どおりに動くようにしてください。
`tests/test_dates.py` はここにあります。";
    assert_eq!(
        extract_requested_artifact_paths(dir.path(), prompt),
        vec!["dates.py", "tests/test_dates.py"]
    );
}

#[test]
fn prose_prompt_yields_no_required_paths_from_free_text() {
    let dir = tempfile::tempdir().unwrap();
    let prompt = "\
The table parser misreads `erg/AA/s/kpc^2` and `10+3J/m/s/kpc2`.
We first saw this in `docs/requirements.txt`, which is not relevant here.
The bug is in astropy/units/format/cds.py.";
    let sources = effective_required_path_sources(
        dir.path(),
        &[],
        prompt,
        &[],
        &RunSessionOptions::default(),
    );
    assert!(sources.prompt_extracted_paths.is_empty());
    assert!(sources.effective_required_paths.is_empty());
}

/// The Issue #1237 corpus pins these tests by name and digest.
const PROSE_CORPUS: &str = "tests/corpus/apps/requested-artifact-prose-paths";

fn prose_corpus_path(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(PROSE_CORPUS)
        .join(name)
}

fn sha256_hex(path: &Path) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(std::fs::read(path).unwrap())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[test]
fn prose_corpus_cases_name_tests_in_this_module() {
    let cases: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(prose_corpus_path("fixtures/synthetic/cases.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(cases["kind"], "synthetic");
    let source = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/minimal_loop/loop_run/requested_artifacts/tests.rs"),
    )
    .unwrap();
    let cases = cases["cases"].as_array().unwrap();
    assert!(!cases.is_empty());
    for case in cases {
        let id = case["id"].as_str().unwrap();
        assert!(case.get("events_sha256").is_none(), "{id} is synthetic");
        let test = case["test"].as_str().unwrap();
        assert!(source.contains(&format!("fn {test}(")), "{id}: {test}");
    }
}

#[test]
fn prose_corpus_fixtures_match_the_manifest_digests() {
    let manifest: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(prose_corpus_path("source-manifest.json")).unwrap(),
    )
    .unwrap();
    let digests = manifest["fixture_sha256"].as_object().unwrap();
    assert_eq!(digests.len(), 1);
    for (name, digest) in digests {
        let actual = sha256_hex(&prose_corpus_path(&format!("fixtures/{name}")));
        assert_eq!(actual, digest.as_str().unwrap(), "{name}");
    }
}
