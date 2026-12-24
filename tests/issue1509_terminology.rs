//! Issue #1509 — user-facing terminology maps to standard concepts.
//!
//! The READMEs, entry docs, CLI help, and crosswalk must keep the four-concept
//! model (Approval, Stack Template, Verification Status, Admin Policy) in sync
//! without renaming flags, JSON keys, routes, or internal contract terms.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

fn repo_path(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(relative)
}

fn read_repo_file(relative: &str) -> String {
    fs::read_to_string(repo_path(relative))
        .unwrap_or_else(|err| panic!("failed to read {relative}: {err}"))
}

fn cli_flag_descriptions(markdown: &str) -> BTreeMap<String, String> {
    markdown
        .lines()
        .filter_map(|line| {
            let row = line.strip_prefix("| ")?.strip_suffix(" |")?;
            let cells = row.split(" | ").collect::<Vec<_>>();
            let flag = cells.first()?.strip_prefix('`')?.strip_suffix('`')?;
            flag.starts_with("--")
                .then(|| (flag.to_string(), cells.get(3).unwrap_or(&"").to_string()))
        })
        .collect()
}

fn flat_whitespace(markdown: &str) -> String {
    markdown.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn readmes_introduce_the_four_concept_model() {
    let english = flat_whitespace(&read_repo_file("README.md"));
    for marker in [
        "**Run**",
        "**Approval**",
        "Pre-flight Approval",
        "**Stack Template**",
        "Stack Preset",
        "Pinned Rule Pack",
        "**Verification Status**",
        "**Admin Policy**",
        "Admin Policy Directory",
        "Spend Cap",
        "Pinned Custom Tools",
    ] {
        assert!(
            english.contains(marker),
            "README.md is missing concept marker {marker:?}"
        );
    }

    let japanese = flat_whitespace(&read_repo_file("README.ja.md"));
    for marker in [
        "**Run**",
        "**承認（Approval）**",
        "実行前承認（Pre-flight Approval",
        "**スタックテンプレート（Stack Template）**",
        "スタックプリセット（Stack Preset",
        "固定ルールパック（Pinned Rule Pack",
        "**検証ステータス（Verification Status）**",
        "**管理ポリシー（Admin Policy）**",
        "管理ポリシーディレクトリ（Admin Policy Directory",
        "費用上限（Spend Cap",
        "固定カスタムツール（Pinned Custom Tools",
    ] {
        assert!(
            japanese.contains(marker),
            "README.ja.md is missing concept marker {marker:?}"
        );
    }
}

#[test]
fn readmes_state_direct_commands_run_without_the_confirmation_card() {
    let english = flat_whitespace(&read_repo_file("README.md"));
    assert!(
        english.contains("Direct commands such as `--prompt` run without this card."),
        "README.md must say direct commands run without the Gate 1 card"
    );
    assert!(
        !english.contains("Every **Run**")
            && !english.contains("goes through four standard concepts"),
        "README.md must not claim every Run goes through the four concepts"
    );

    let japanese = flat_whitespace(&read_repo_file("README.ja.md"));
    assert!(
        japanese.contains("`--prompt` などの直接コマンドはこのカードなしで実行されます。"),
        "README.ja.md must say direct commands run without the Gate 1 card"
    );
    assert!(
        !japanese.contains("すべての **Run**")
            && !japanese.contains("4 つの標準的な概念を通ります"),
        "README.ja.md must not claim every Run goes through the four concepts"
    );

    let crosswalk = flat_whitespace(&read_repo_file("docs/README.md"));
    assert!(
        crosswalk.contains(
            "The confirmation card before a REPL or GUI Run; direct commands such as `--prompt` run without it."
        ),
        "docs/README.md Gate 1 row must limit the card to REPL and GUI Runs"
    );
    let entry = flat_whitespace(&read_repo_file("docs/user/getting-started-cli.md"));
    assert!(
        entry.contains("direct commands such as `--prompt` run without this card"),
        "getting-started-cli.md must state that direct commands skip the card"
    );
}

#[test]
fn entry_docs_explain_the_standard_concepts_consistently() {
    for (path, markers) in [
        (
            "docs/user/getting-started-cli.md",
            &[
                "**Run**",
                "**Approval**",
                "Pre-flight Approval",
                "**Stack Template**",
                "Stack Preset",
                "Pinned Rule Pack",
                "Verification Status",
                "Admin Policy",
                "Admin Policy Directory",
                "Spend Cap",
                "Pinned Custom Tools",
            ][..],
        ),
        (
            "docs/user/getting-started-gui.md",
            &[
                "**Run**",
                "Pre-flight Approval",
                "**Stack Template**",
                "Stack Preset",
                "Pinned Rule Pack",
                "Verification Status",
                "Admin Policy",
                "Admin Policy Directory",
                "Spend Cap",
                "Pinned Custom Tools",
            ][..],
        ),
    ] {
        let markdown = flat_whitespace(&read_repo_file(path));
        for &marker in markers {
            assert!(
                markdown.contains(marker),
                "{path} is missing terminology marker {marker:?}"
            );
        }
    }
}

#[test]
fn docs_index_carries_the_internal_to_user_facing_crosswalk() {
    let markdown = read_repo_file("docs/README.md");
    let flat = flat_whitespace(&markdown);
    for marker in [
        "## Terminology crosswalk",
        "**Approval** (Pre-flight Approval), **Stack Template**, **Verification Status**, and **Admin Policy**",
        "**Stack Template** is the 4-concept name covering a **Stack Preset** (`profile`) and an optional **Pinned Rule Pack** (`pack`).",
        "| `Gate 1` | Pre-flight Approval |",
        "| `Trial` (GUI) / `Run` (CLI) | Run |",
        "| `assurance` | Verification Status / Level |",
        "| `Profile` | Stack Preset |",
        "| `Pack` | Pinned Rule Pack |",
        "| `operator root` | Admin Policy Directory |",
        "| `run budget` | Spend Cap |",
        "| `profile tools` | Pinned Custom Tools |",
    ] {
        assert!(
            flat.contains(marker),
            "docs/README.md is missing crosswalk marker {marker:?}"
        );
    }
    for marker in [
        "`ConfirmationIdentity` / `card_hash` keep the internal name",
        "the JSON key stays `assurance`",
        "The JSON key stays `run_budget`",
        "/try/",
        "`トライアル`",
    ] {
        assert!(
            flat.contains(marker),
            "docs/README.md is missing compatibility note {marker:?}"
        );
    }
}

#[test]
fn changed_help_descriptions_match_the_english_reference_and_lead_with_standard_terms() {
    const CHANGED_FLAGS: &[(&str, &str)] = &[
        ("--prompt", "minimal-loop Run"),
        ("--packs", "Pinned Rule Pack"),
        ("--runs", "Runs"),
        ("--operator-check", "Admin Policy"),
        ("--pack", "Pinned Rule Pack"),
        ("--extension-root", "Pinned Rule Packs"),
        ("--profile", "Stack Preset"),
        ("--lang", "Pre-flight Approval"),
    ];
    let documented = cli_flag_descriptions(&read_repo_file("docs/guide/en/cli-reference.md"));
    let command = commandagent::provider_cli::command();
    for &(flag, marker) in CHANGED_FLAGS {
        let name = flag.trim_start_matches("--");
        let argument = command
            .get_arguments()
            .find(|argument| argument.get_long() == Some(name))
            .unwrap_or_else(|| panic!("{flag} is not defined"));
        let help = argument
            .get_help()
            .unwrap_or_else(|| panic!("{flag} has no Clap help description"))
            .to_string();
        assert!(
            help.contains(marker),
            "{flag} help does not lead with {marker:?}: {help}"
        );
        assert_eq!(
            documented.get(flag),
            Some(&help),
            "{flag} help differs from docs/guide/en/cli-reference.md"
        );
    }
}

#[test]
fn japanese_reference_uses_the_user_facing_terms() {
    let markdown = read_repo_file("docs/guide/ja/cli-reference.md");
    for marker in [
        "実行前承認（Pre-flight Approval、Gate 1）",
        "スタックプリセット（Stack Preset、profile）",
        "固定ルールパック（Pinned Rule Pack）",
        "管理ポリシー（Admin Policy）",
        "管理ポリシーディレクトリ = operator root",
        "固定カスタムツール = profile tools",
        "費用上限 = run budget",
    ] {
        assert!(
            markdown.contains(marker),
            "docs/guide/ja/cli-reference.md is missing {marker:?}"
        );
    }
}
