#![cfg(unix)]

//! Issue #1390: the Bash path tokenizer's `consume_expansion` read a `${`
//! expansion as if a closing brace always existed. When a command line ends
//! inside an unclosed `${`, `matching_brace` returns `None`, and the
//! `chars.len() - 1` fallback could sit before `index + 2`, so the slice
//! `chars[index + 2..close]` had its start after its end and panicked. The
//! fallback now never ends before `index + 2`, which leaves every input that
//! did not panic unchanged and treats the trailing `${` as the closed branch
//! treats `${}`: dynamic, and not a simple variable.
//!
//! These tests drive the public predicate directly. They never run a shell and
//! never set an environment variable. An unclosed expansion must never admit a
//! path that its closed spelling refuses.

use std::path::{Path, PathBuf};

use commandagent::tools::bash::path_confinement_rejection;

struct Fixture {
    dir: tempfile::TempDir,
    root: PathBuf,
}

/// A tempdir under the Cargo target directory, never under a read-allowed
/// system prefix (`/usr`, `/bin`, `/opt`, `/etc`, `/tmp`), so the decision for
/// an outside path reads the same on macOS and Linux.
fn fixture() -> Fixture {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("issue1390");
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
fn rejects(command: &str, root: &Path) -> bool {
    path_confinement_rejection(command, root).is_some()
}

/// No input ending inside an unclosed `${` may panic. The unclosed word is
/// judged like the same expansion written closed (`${}`), so a path that the
/// closed spelling refuses is refused here too. `${` alone, `${` after a
/// command, and `${foo` without a closing brace are the Issue's shapes.
#[test]
fn unclosed_expansion_at_end_of_line_does_not_panic() {
    let fixture = fixture();
    let root = &fixture.root;
    for (label, unclosed, closed) in [
        ("bare", "${", "${}"),
        ("after a command", "echo ${", "echo ${}"),
        ("with a name", "${foo", "${foo}"),
    ] {
        let result = std::panic::catch_unwind(|| path_confinement_rejection(unclosed, root));
        assert!(
            result.is_ok(),
            "{label}: path_confinement_rejection panicked for {unclosed:?}"
        );
        // The closed spelling is what the tokenizer already read; both are
        // dynamic and neither may be admitted (`${}` has empty content, which
        // is not an identifier, and `${foo` keeps the closed decision).
        assert_eq!(
            rejects(unclosed, root),
            rejects(closed, root),
            "{label}: {unclosed:?} must decide like {closed:?}"
        );
        assert!(
            rejects(unclosed, root),
            "{label}: an unclosed expansion has no provable value: {unclosed:?}"
        );
    }
}

/// The same three shapes followed by an absolute path, both outside and inside
/// the workspace. The unclosed spelling must not admit a path that its closed
/// spelling refuses; an outside path is refused directly.
#[test]
fn unclosed_expansion_before_a_path_is_never_more_permissive() {
    let fixture = fixture();
    let root = &fixture.root;
    let outside = outside(&fixture);
    let inside = inside(&fixture);
    for (label, unclosed, closed) in [
        ("bare", "${", "${}"),
        ("after a command", "echo ${", "echo ${}"),
        ("with a name", "${foo", "${foo}"),
    ] {
        for (wall, path) in [("outside", &outside), ("inside", &inside)] {
            for (join, separator) in [("joined", ""), ("separated", " ")] {
                let unclosed_command = format!("{unclosed}{separator}{path}");
                let closed_command = format!("{closed}{separator}{path}");
                let result = std::panic::catch_unwind(|| {
                    path_confinement_rejection(&unclosed_command, root)
                });
                assert!(
                    result.is_ok(),
                    "{label}/{wall}/{join}: panicked for {unclosed_command:?}"
                );
                if wall == "outside" {
                    assert!(
                        rejects(&unclosed_command, root),
                        "{label}/{join}: the outside path must stay refused: {unclosed_command:?}"
                    );
                }
                assert!(
                    !rejects(&closed_command, root) || rejects(&unclosed_command, root),
                    "{label}/{wall}/{join}: {unclosed_command:?} admits what the closed \
                     spelling {closed_command:?} refuses"
                );
            }
        }
    }
}

/// A deterministic generator (a fixed-seed LCG; no new dependency) mixing `$`,
/// `{`, `}`, `(`, `)`, a backtick, `/`, quotes, ASCII alphanumerics, and
/// whitespace. Any panic in the confinement scan fails the test with the
/// generated input.
#[test]
fn generated_unclosed_mixed_strings_never_panic() {
    const ALPHABET: &[char] = &[
        '$', '{', '}', '(', ')', '`', '/', '\'', '"', 'a', 'b', 'c', '0', '1', ' ', '\t', '\n',
    ];
    let fixture = fixture();
    let mut state = 0x0000_1390_0000_0001u64;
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
