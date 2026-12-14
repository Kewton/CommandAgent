#![cfg(unix)]

//! Issue #1386: the Bash path-confinement scan ended a path candidate at the
//! first whitespace character and then advanced its byte index by one, which
//! slices inside a multi-byte whitespace character (U+00A0, U+2003, U+3000)
//! on the next iteration and panics. The scan now advances by the terminating
//! character's UTF-8 length.
//!
//! These tests drive the public predicate directly. They never run a shell and
//! never set an environment variable. Each multi-byte-whitespace command is
//! compared with the same command written with an ASCII space: the fix must
//! remove the panic without changing any decision.

use std::path::{Path, PathBuf};

use commandagent::tools::bash::path_confinement_rejection;

/// The multi-byte whitespace characters named by the Issue.
const MULTIBYTE_WHITESPACE: [(&str, char); 3] = [
    ("U+00A0 NO-BREAK SPACE", '\u{a0}'),
    ("U+2003 EM SPACE", '\u{2003}'),
    ("U+3000 IDEOGRAPHIC SPACE", '\u{3000}'),
];

struct Fixture {
    dir: tempfile::TempDir,
    root: PathBuf,
}

/// A tempdir under the Cargo target directory, never under a read-allowed
/// system prefix (`/usr`, `/bin`, `/opt`, `/etc`, `/tmp`), so the decision for
/// an outside path reads the same on macOS and Linux.
fn fixture() -> Fixture {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("issue1386");
    std::fs::create_dir_all(&base).unwrap();
    let dir = tempfile::tempdir_in(base).unwrap();
    let root = dir.path().join("ws");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("inside.txt"), "x").unwrap();
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("passwd"), "x").unwrap();
    let root = root.canonicalize().unwrap();
    Fixture { dir, root }
}

fn outside(fixture: &Fixture) -> String {
    fixture
        .dir
        .path()
        .join("outside/passwd")
        .to_string_lossy()
        .to_string()
}

fn inside(fixture: &Fixture) -> String {
    fixture
        .root
        .join("inside.txt")
        .to_string_lossy()
        .to_string()
}

/// The observable decision, without the message or guidance text.
fn decision(command: &str, root: &Path) -> Option<(String, String)> {
    path_confinement_rejection(command, root).map(|rejection| (rejection.path, rejection.operation))
}

/// An assignment word places the absolute path inside a word that does not
/// start with `/`, which is the shape the embedded absolute-path scan reads.
fn assignment(path: &str, suffix: &str) -> String {
    format!("X={path}{suffix}")
}

/// A path at the end of the line followed by the whitespace character.
#[test]
fn line_end_path_before_multibyte_whitespace_matches_the_ascii_decision() {
    let fixture = fixture();
    let inside = inside(&fixture);
    let outside = outside(&fixture);
    for (name, whitespace) in MULTIBYTE_WHITESPACE {
        for (label, path, rejected) in [
            ("outside", outside.as_str(), true),
            ("inside", inside.as_str(), false),
        ] {
            let multibyte = assignment(path, &whitespace.to_string());
            let ascii = assignment(path, " ");
            let actual = decision(&multibyte, &fixture.root);
            assert_eq!(
                actual.is_some(),
                rejected,
                "{name} ({label}): {}",
                decision_message(&multibyte, &actual)
            );
            assert_eq!(
                actual,
                decision(&ascii, &fixture.root),
                "{name} ({label}): a multi-byte whitespace must decide like an ASCII space"
            );
        }
    }
}

/// A path, the whitespace character, then a second path on the same line. The
/// scan must continue after the multi-byte whitespace and find the second
/// candidate, just as it does after an ASCII space.
#[test]
fn second_path_after_multibyte_whitespace_matches_the_ascii_decision() {
    let fixture = fixture();
    let inside = inside(&fixture);
    let outside = outside(&fixture);
    for (name, whitespace) in MULTIBYTE_WHITESPACE {
        for (label, first, second, expected) in [
            (
                "inside then outside",
                inside.as_str(),
                outside.as_str(),
                outside.as_str(),
            ),
            (
                "outside then inside",
                outside.as_str(),
                inside.as_str(),
                outside.as_str(),
            ),
        ] {
            let multibyte = assignment(first, &format!("{whitespace}{second}"));
            let ascii = assignment(first, &format!(" {second}"));
            let rejection = path_confinement_rejection(&multibyte, &fixture.root)
                .unwrap_or_else(|| panic!("{name} ({label}): allowed {multibyte:?}"));
            assert_eq!(
                rejection.path, expected,
                "{name} ({label}): the outside path must still be refused"
            );
            assert_eq!(
                decision(&multibyte, &fixture.root),
                decision(&ascii, &fixture.root),
                "{name} ({label}): a multi-byte whitespace must decide like an ASCII space"
            );
        }
    }
}

/// A deterministic generator (a fixed-seed LCG; no new dependency) mixing
/// ASCII, multi-byte whitespace, `/`, quotes, `$`, and alphanumerics. Any
/// panic in the confinement scan fails the test with the generated input.
#[test]
fn generated_strings_never_panic_in_the_confinement_scan() {
    const ALPHABET: &[char] = &[
        'a', 'b', 'c', '0', '1', '/', ' ', '\t', '\u{a0}', '\u{2003}', '\u{3000}', '\'', '"', '`',
        '$', '=', ';', '|', '&', '(', ')', '[', ']', '{', '}', '\\', '\n', '.', '-', ':',
    ];
    let fixture = fixture();
    let mut state = 0x0000_1386_0000_0001u64;
    for case in 0..4_000usize {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let length = ((state >> 59) as usize) % 41;
        let mut text = String::new();
        for _ in 0..length {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            text.push(ALPHABET[((state >> 33) as usize) % ALPHABET.len()]);
        }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            path_confinement_rejection(&text, &fixture.root)
        }));
        assert!(
            result.is_ok(),
            "path_confinement_rejection panicked for generated case {case}: {text:?}"
        );
    }
}

fn decision_message(command: &str, actual: &Option<(String, String)>) -> String {
    format!("{command:?} decided {actual:?}")
}
