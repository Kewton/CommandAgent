//! A cut or a shell slice of a registered secret must not show the fragment.
//! Every value here is made up by [`token`].
//!
//! Limits, by design: encoded or reordered output (`rev`, `base64`, `tr`, hex
//! dumps) is not followed, and a slice shorter than
//! `MIN_SECRET_FRAGMENT_LEN` characters made by a shell command stays as it is.

use std::path::{Path, PathBuf};

use commandagent::sensitive_data::{
    MIN_SECRET_FRAGMENT_LEN, SecretCatalog, collect_scoped_dotenv, install_scope,
};
use commandagent::tools::workspace_policy::WorkspacePolicy;
use commandagent::tools::{bash, edit, grep, read};

/// Deterministic made-up text with no repeated window.
fn token(seed: u64, len: usize) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnpqrstuvwxyz23456789";
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            ALPHABET[(state % ALPHABET.len() as u64) as usize] as char
        })
        .collect()
}

fn multiline(seed: u64, lines: usize, width: usize) -> String {
    (0..lines)
        .map(|index| token(seed + index as u64, width))
        .collect::<Vec<_>>()
        .join("\n")
}

struct Workspace {
    _dir: tempfile::TempDir,
    root: PathBuf,
    catalog: SecretCatalog,
}

impl Workspace {
    fn new(values: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let mut catalog = SecretCatalog::new();
        for value in values {
            catalog.register(value);
        }
        install_scope(catalog.clone(), Some(&root), None);
        Self {
            _dir: dir,
            root,
            catalog,
        }
    }

    fn file(&self, content: &str) -> PathBuf {
        let path = self.root.join("notes.txt");
        std::fs::write(&path, content).unwrap();
        path
    }

    fn read(&self, path: &Path, start: Option<usize>, end: Option<usize>) -> String {
        read::run(&self.root, path, start, end, WorkspacePolicy::NormalTask).unwrap()
    }

    fn grep(&self, pattern: &str) -> String {
        grep::run(&self.root, pattern, None, true, WorkspacePolicy::NormalTask).unwrap()
    }
}

/// No `len`-byte piece of any line of `value` is in `output`.
fn assert_no_piece(output: &str, value: &str, len: usize) {
    for line in value.lines() {
        for start in 0..=line.len().saturating_sub(len) {
            let piece = &line[start..(start + len).min(line.len())];
            assert!(
                !output.contains(piece),
                "a {len}-byte piece at {start} is shown"
            );
        }
    }
}

/// Filler lines of exactly `bytes` bytes, ending in a newline.
fn filler(bytes: usize) -> String {
    let mut out = "-".repeat(99);
    out.push('\n');
    let mut out = out.repeat(bytes / 100);
    out.push_str(&"-".repeat(bytes % 100));
    out
}

const PIECE: usize = 8;

#[test]
fn read_cut_at_the_byte_cap_shows_no_piece_of_a_single_line_value() {
    let value = token(1, 3_000);
    let ws = Workspace::new(&[&value]);
    let path = ws.file(&format!("{}{value}\ntail\n", filler(23_000)));
    let output = ws.read(&path, Some(1), None);
    assert!(output.contains("<redacted>"), "no marker");
    assert_no_piece(&output, &value, PIECE);
}

#[test]
fn read_cut_at_the_byte_cap_shows_no_piece_of_a_multiline_value() {
    let value = multiline(100, 40, 64);
    let ws = Workspace::new(&[&value]);
    let path = ws.file(&format!("{}{value}\ntail\n", filler(23_000)));
    let output = ws.read(&path, Some(1), None);
    assert!(output.contains("<redacted>"), "no marker");
    assert_no_piece(&output, &value, PIECE);
}

#[test]
fn read_range_and_line_cap_edges_show_no_piece_and_keep_line_numbers() {
    let value = multiline(200, 30, 64);
    let ws = Workspace::new(&[&value]);
    // The value is on lines 391-420, across the 400-line cap.
    let head = "a\n".repeat(390);
    let path = ws.file(&format!("{head}{value}\nAFTER\n"));
    let capped = ws.read(&path, Some(1), None);
    assert_no_piece(&capped, &value, PIECE);
    // Heading, then 400 lines: 390 filler and 10 lines of the value.
    assert_eq!(capped.lines().count(), 401);
    // A range that starts and ends inside the value.
    let inside = ws.read(&path, Some(400), Some(410));
    assert_no_piece(&inside, &value, PIECE);
    assert_eq!(inside.lines().count(), 12);
    let after = ws.read(&path, Some(421), Some(421));
    assert_eq!(after.lines().nth(1), Some("AFTER"));
}

#[test]
fn read_summary_edges_show_no_piece_and_keep_line_numbers() {
    let head_value = multiline(300, 20, 64);
    let tail_value = multiline(400, 20, 64);
    let single = token(5, 1_000);
    let ws = Workspace::new(&[&head_value, &tail_value, &single]);
    // Line 1 is the single-line value; the multiline ones cross line 120 and
    // the start of the last 80 lines (line 421 of 500).
    let mut lines = vec![single.clone()];
    lines.resize(110, "a".repeat(40));
    lines.extend(head_value.lines().map(str::to_string));
    lines.resize(410, "b".repeat(40));
    lines.extend(tail_value.lines().map(str::to_string));
    lines.resize(499, "c".repeat(40));
    lines.push("LAST".to_string());
    let path = ws.file(&lines.join("\n"));
    let output = ws.read(&path, None, None);
    assert!(output.contains("file summarized"));
    for value in [&head_value, &tail_value, &single] {
        assert_no_piece(&output, value, PIECE);
    }
    assert!(output.contains("500: LAST"));
    assert!(output.contains("120: <redacted>"));
    assert!(output.contains("421: <redacted>"));
}

#[test]
fn grep_shows_no_piece_and_keeps_line_numbers() {
    let value = multiline(500, 10, 64);
    let single = token(9, 2_000);
    let ws = Workspace::new(&[&value, &single]);
    ws.file(&format!("first\n{value}\n{single}\nMARK\n"));
    // A pattern that matches inside the values still finds the lines.
    let output = ws.grep(".");
    assert_no_piece(&output, &value, PIECE);
    assert_no_piece(&output, &single, PIECE);
    for number in 2..=12 {
        assert!(output.contains(&format!("notes.txt:{number}:<redacted>")));
    }
    assert!(output.contains("notes.txt:13:MARK"));
}

#[test]
fn grep_cut_at_the_byte_cap_shows_no_piece() {
    for value in [token(11, 5_000), multiline(600, 60, 64)] {
        let ws = Workspace::new(&[&value]);
        let line = "-".repeat(1_000);
        let before = format!("{line}\n").repeat(22);
        ws.file(&format!("{before}{value}\n"));
        let output = ws.grep(".");
        assert!(output.contains("<redacted>"), "no marker");
        assert_no_piece(&output, &value, PIECE);
    }
}

#[test]
fn shell_slices_of_a_value_are_redacted() {
    let value = token(13, 200);
    let ws = Workspace::new(&[&value]);
    ws.file(&format!("{value}\n"));
    for command in [
        "head -c 40 notes.txt",
        "tail -c 41 notes.txt",
        "cut -c 50-90 notes.txt",
        "cut -c 1-16 notes.txt",
    ] {
        let output = bash::run_checked(command, &ws.root, true).unwrap();
        assert!(output.contains("<redacted>"), "{command}");
        assert_no_piece(&output, &value, MIN_SECRET_FRAGMENT_LEN);
    }
}

#[test]
fn fragment_threshold_boundaries() {
    let value = token(17, 64);
    let ws = Workspace::new(&[&value]);
    let at = &value[10..10 + MIN_SECRET_FRAGMENT_LEN];
    let below = &value[10..10 + MIN_SECRET_FRAGMENT_LEN - 1];
    assert_eq!(
        ws.catalog.scrub(&format!("x {at} y")),
        "x <redacted> y".to_string()
    );
    assert_eq!(
        ws.catalog.scrub(&format!("x {below} y")),
        format!("x {below} y")
    );
}

#[test]
fn a_value_no_longer_than_the_threshold_is_matched_whole_only() {
    let value = token(19, MIN_SECRET_FRAGMENT_LEN);
    let ws = Workspace::new(&[&value]);
    let part = &value[..MIN_SECRET_FRAGMENT_LEN - 1];
    assert_eq!(ws.catalog.scrub(part), part);
    assert_eq!(ws.catalog.scrub(&value), "<redacted>");
}

#[test]
fn a_value_added_after_a_scrub_is_matched_in_parts() {
    let first = token(23, 40);
    let second = token(29, 40);
    let ws = Workspace::new(&[&first]);
    let mut catalog = ws.catalog.clone();
    assert_eq!(catalog.scrub(&second[..20]), &second[..20]);
    catalog.register(&second);
    assert_eq!(catalog.scrub(&second[..20]), "<redacted>");
}

#[test]
fn the_threshold_counts_characters_not_bytes() {
    let value = "鍵の値の作り物あいうえおかきくけこさしすせそ";
    let ws = Workspace::new(&[value]);
    let piece = |len: usize| value.chars().take(len).collect::<String>();
    let at = piece(MIN_SECRET_FRAGMENT_LEN);
    let below = piece(MIN_SECRET_FRAGMENT_LEN - 1);
    assert_eq!(ws.catalog.scrub(&format!("[{at}]")), "[<redacted>]");
    assert_eq!(ws.catalog.scrub(&below), below);
}

#[test]
fn a_piece_is_taken_from_one_line_of_a_value() {
    let long = token(31, 40);
    let value = format!("{long}\nshort_tail_line");
    let ws = Workspace::new(&[&value]);
    assert_eq!(ws.catalog.scrub(&long[..20]), "<redacted>");
    // A window across the line break is not a piece, so the break stays.
    let across = format!("{}\nshort_tail", &long[30..]);
    assert_eq!(ws.catalog.scrub(&across), across);
    assert_eq!(ws.catalog.scrub(&value), "<redacted>");
}

#[test]
fn a_fixed_label_inside_a_value_stays() {
    let part = token(37, 30);
    let ws = Workspace::new(&[&format!("TUI command failed: {part}")]);
    let text = format!("TUI command failed: other\n{}", &part[..20]);
    assert_eq!(
        ws.catalog.scrub(&text),
        "TUI command failed: other\n<redacted>"
    );
}

#[test]
fn a_public_name_inside_a_value_stays_and_a_short_extension_is_hidden() {
    for name in [
        "openai-compatible",
        "community-mini-app",
        "chat_completions",
    ] {
        let value = format!("issue1137-{name}-secret-9876543210");
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("DUMMY_API_KEY", &value)
            .unwrap();

        assert_eq!(catalog.scrub(name), name, "{name}");
        assert_eq!(
            catalog.scrub(&format!("provider {name} provider")),
            format!("provider {name} provider"),
            "{name}"
        );
        assert_eq!(catalog.scrub(&value), "<redacted>", "{name}");

        let extended = format!("{name}-s");
        let scrubbed = catalog.scrub(&format!("x {extended} y"));
        assert_ne!(scrubbed, format!("x {extended} y"), "{name}");
        for window in extended.as_bytes().windows(MIN_SECRET_FRAGMENT_LEN) {
            let window = std::str::from_utf8(window).unwrap();
            if name.contains(window) {
                continue;
            }
            assert!(
                !scrubbed.contains(window),
                "{name}: window {window} survived in {scrubbed}"
            );
        }
    }
}

fn plain(value: &str) -> SecretCatalog {
    let mut catalog = SecretCatalog::new();
    catalog.register_plain(value).unwrap();
    catalog
}

/// The pieces of `part` are replaced.
fn hides(catalog: &SecretCatalog, part: &str) -> bool {
    let piece = &part[..MIN_SECRET_FRAGMENT_LEN + 1];
    catalog.scrub(&format!("x {piece} y")) == "x <redacted> y"
}

#[test]
fn an_ordinary_setting_is_matched_whole_only() {
    for (value, other) in [
        ("http://localhost:11434/v1", "http://localhost:3000/health"),
        (
            "https://api.example.com/v1/chat-completions",
            "https://api.example.com/v2",
        ),
        (
            "database.internal.example:5432",
            "database.internal.example:6000",
        ),
        (
            "/Users/example/share/work/project/data",
            "/Users/example/share/work/other",
        ),
        ("/tmp/commandagent-501/blobs", "/tmp/commandagent-501/s"),
        (
            "github.com/example/project-repository",
            "github.com/example/project-other",
        ),
        ("localhost:3001/api/v1/users", "localhost:3001/api/v1/teams"),
        ("claude-sonnet-4-5-20250929", "claude-sonnet-4-5-latest"),
        ("qwen3.6:35b-a3b-coding-mlx", "qwen3.6:35b-a3b-instruct"),
        (
            "the quick brown fox jumps over the lazy dog",
            "the quick brown fox sleeps",
        ),
        (
            "https://registry.internal.example/@scope/package",
            "https://registry.internal.example/@scope/other",
        ),
        (
            "http://localhost:3001,http://localhost:3002",
            "http://localhost:9999",
        ),
    ] {
        let catalog = plain(value);
        assert_eq!(catalog.scrub(other), other, "{value}");
        assert_eq!(catalog.scrub(value), "<redacted>", "{value}");
    }
}

#[test]
fn a_url_with_userinfo_or_query_hides_those_parts_only() {
    let secret = token(41, 32);
    for value in [
        format!("postgres://app:{secret}@db.internal.example:5432/appdb"),
        format!("postgres://app:pw@{secret}@db.internal.example:5432/appdb"),
        format!("https://api.internal.example/v1/things?token={secret}"),
        format!("https://hooks.internal.example/services/{secret}"),
    ] {
        let catalog = plain(&value);
        assert!(hides(&catalog, &secret), "{value}");
        for other in [
            "postgres://db.internal.example:5432/appdb",
            "https://api.internal.example/v1/things",
            "https://hooks.internal.example/services/",
        ] {
            assert_eq!(catalog.scrub(other), other, "{value}");
        }
    }
}

#[test]
fn a_value_that_cannot_be_told_from_a_key_keeps_its_pieces() {
    for value in [
        token(43, 40),
        format!("sk-proj-{}", token(47, 30)),
        "0f9d2c4e-7b1a-4c3d-9e8f-1a2b3c4d5e6f".to_string(),
        format!("host=db;password={}", token(53, 24)),
        format!("Bearer {}", token(59, 24)),
        format!("user:{}@db.internal.example", token(61, 24)),
        format!("postgres://app:pw/{}@db.internal.example", token(71, 24)),
    ] {
        let catalog = plain(&value);
        let tail = &value[value.len() - MIN_SECRET_FRAGMENT_LEN - 1..];
        assert!(hides(&catalog, tail), "{value}");
    }
}

#[test]
fn a_credential_name_wins_in_either_order_and_across_merge_and_clone() {
    let value = "http://localhost:11434/v1";
    let part = &value[..MIN_SECRET_FRAGMENT_LEN + 1];
    let mut credential = SecretCatalog::new();
    credential.register_credential("A_TOKEN", value).unwrap();
    assert!(hides(&credential.clone(), part));

    let mut plain_first = plain(value);
    // The index of the plain value is built before the name is known.
    assert!(!hides(&plain_first, part));
    plain_first.register_credential("A_TOKEN", value).unwrap();
    assert!(hides(&plain_first, part));

    let mut plain_last = credential.clone();
    plain_last.register_plain(value).unwrap();
    assert!(hides(&plain_last, part));

    for (into, from) in [
        (plain(value), credential.clone()),
        (credential.clone(), plain(value)),
        (SecretCatalog::new(), credential),
    ] {
        let mut merged = into.clone();
        merged.try_merge(&from).unwrap();
        assert!(hides(&merged, part));
        let mut merged = into;
        merged.merge(&from);
        assert!(hides(&merged, part));
    }
    let mut merged = SecretCatalog::new();
    merged.merge(&plain(value));
    assert!(!hides(&merged, part));
}

#[test]
fn a_dotenv_url_leaves_source_lines_to_read_and_edit() {
    let key = token(67, 40);
    let ws = Workspace::new(&[]);
    std::fs::write(
        ws.root.join(".env"),
        format!("VITE_API_URL=http://localhost:11434/v1\nAPI_KEY={key}\n"),
    )
    .unwrap();
    let catalog = collect_scoped_dotenv(&ws.root).unwrap().catalog;
    install_scope(catalog, Some(&ws.root), None);

    let line = "const DEV: &str = \"http://localhost:3000\";";
    let source = format!("// dev server\n{line}\n// {}\n", &key[5..30]);
    let path = ws.file(&source);
    let shown = ws.read(&path, None, None);
    assert_eq!(shown.lines().nth(2), Some(line));
    assert_eq!(shown.lines().nth(3), Some("// <redacted>"));

    edit::run(&ws.root, &path, line, "const DEV: &str = \"\";", false).unwrap();
}

#[test]
fn large_output_is_scrubbed_in_reasonable_time() {
    let values = (0..50).map(|n| token(1_000 + n, 64)).collect::<Vec<_>>();
    let ws = Workspace::new(&values.iter().map(String::as_str).collect::<Vec<_>>());
    let mut text = String::new();
    let mut n = 0u64;
    while text.len() < 4 * 1024 * 1024 {
        text.push_str(&token(50_000 + n, 79));
        text.push('\n');
        n += 1;
    }
    let started = std::time::Instant::now();
    assert_eq!(ws.catalog.scrub(&text), text);
    let elapsed = started.elapsed();
    eprintln!("scrubbed {} bytes in {elapsed:?}", text.len());
    assert!(elapsed.as_secs() < 30, "{elapsed:?}");
}
