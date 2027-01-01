//! The Kev branch of Read cuts at its own byte cap. Kev is enabled for the
//! whole process, so this test has its own binary.

use commandagent::sensitive_data::{SecretCatalog, install_scope};
use commandagent::tools::workspace_policy::WorkspacePolicy;

#[test]
fn kev_delegated_read_cut_shows_no_piece_of_a_value() {
    commandagent::minimal_loop::kev_client::set_cli_kev_enabled(true);
    let value = "Qz7".to_string() + &(0..400).map(|n| format!("k{n:04}q")).collect::<String>();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut catalog = SecretCatalog::new();
    catalog.register(&value);
    install_scope(catalog, Some(&root), None);
    let path = root.join("notes.txt");
    let filler = format!("{}\n", "-".repeat(99)).repeat(1_200);
    std::fs::write(&path, format!("{filler}{value}\nTAIL\n")).unwrap();

    let output =
        commandagent::tools::read::run(&root, &path, None, None, WorkspacePolicy::NormalTask)
            .unwrap();
    assert!(output.contains("<redacted>"), "no marker");
    for start in 0..value.len() - 8 {
        assert!(
            !output.contains(&value[start..start + 8]),
            "piece at {start}"
        );
    }
}
