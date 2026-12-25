use std::path::Path;

use serde_json::Value;

fn read_json(path: impl AsRef<Path>) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

#[test]
fn issue459_fixture_results_copy_has_required_cases() {
    let matrix = read_json(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/management/issue-459/fixture-results.json"),
    );
    let cases = matrix["results"]
        .as_array()
        .expect("fixture results array")
        .iter()
        .filter_map(|row| row["case"].as_str())
        .collect::<Vec<_>>();
    for required in [
        "aligned",
        "aligned-observable",
        "missing-list",
        "wrong-field",
    ] {
        assert!(
            cases.contains(&required),
            "missing fixture case {required}: {cases:?}"
        );
    }
}
