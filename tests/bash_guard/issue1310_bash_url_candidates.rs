#![cfg(unix)]

//! Issue #1310 (RC-3a split from #1309): a `//host/...` run that immediately
//! follows an allowlisted non-file URL scheme (`http:`, `https:`, `ftp:`,
//! `ws:`, `wss:`, ASCII case-insensitive) is the URL's authority, not an
//! absolute filesystem path. A URL in a quoted or unquoted string therefore no
//! longer trips the Bash path-confinement guard.
//!
//! The rule is deliberately narrow. `file:` URLs, empty hosts (`///`), a
//! missing `//` after the scheme, and a scheme preceded by an identifier
//! character keep producing a path candidate. Removing a URL candidate never
//! stops the scan of the rest of the line.
//!
//! These tests drive the public predicate directly. They never run a shell and
//! never set an environment variable.

use std::path::{Path, PathBuf};

use commandagent::tools::bash::{BashPathConfinementRejection, path_confinement_rejection};

struct Fixture {
    dir: tempfile::TempDir,
    root: PathBuf,
}

/// A tempdir outside the read-allowed system prefixes (`/usr`, `/bin`,
/// `/opt`, `/etc`, `/tmp`), so no rejection depends on how the host
/// canonicalizes a system path (`/etc` is a symlink to `/private/etc` on
/// macOS, and `/tmp` is a system prefix on Linux).
fn tempdir() -> tempfile::TempDir {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("create tempdir");
    assert!(
        !["/usr", "/bin", "/opt", "/etc", "/tmp"]
            .iter()
            .any(|prefix| dir.path().starts_with(prefix)),
        "the fixture tempdir must not sit under a system prefix: {}",
        dir.path().display()
    );
    dir
}

fn fixture() -> Fixture {
    let dir = tempdir();
    let root = dir.path().join("ws");
    std::fs::create_dir_all(&root).unwrap();
    Fixture {
        dir,
        root: root.canonicalize().unwrap(),
    }
}

/// A path that leaves the workspace and no system-prefix rule admits, so the
/// rejection reads the same on macOS and Linux.
fn outside(dir: &Path) -> String {
    dir.join("outside/passwd").to_string_lossy().to_string()
}

fn rejection(command: &str, root: &Path) -> BashPathConfinementRejection {
    path_confinement_rejection(command, root).unwrap_or_else(|| panic!("allowed {command}"))
}

/// Issue #1310 Hostile row 1: an allowlisted URL authority produces no path
/// candidate, quoted or not.
#[test]
fn allowlisted_url_authorities_are_not_path_candidates() {
    let fixture = fixture();
    for command in [
        r#"python -c "print('http://user:pass@example.com')""#,
        "curl https://example.com/a",
        "HTTP://EXAMPLE.COM/x",
        "wss://h/x",
        "ftp://h/x",
        "ws://h/x",
    ] {
        assert!(
            path_confinement_rejection(command, &fixture.root).is_none(),
            "{command}"
        );
    }
}

/// Issue #1310 Hostile row 2: `file:` URLs, empty hosts (`///`), and a missing
/// `//` after the scheme keep producing a path candidate.
#[test]
fn file_urls_empty_hosts_and_missing_slashes_stay_rejected() {
    let fixture = fixture();
    let outside = outside(fixture.dir.path());
    for command in [
        format!(r#"python -c "open('file://{outside}')""#),
        format!("file:{outside}"),
        format!("http://{outside}"),
        format!("http:{outside}"),
        "cat http://".to_string(),
        "cat http:///".to_string(),
    ] {
        let rejection = rejection(&command, &fixture.root);
        assert_eq!(rejection.operation, "path reference", "{command}");
    }
}

/// Issue #1310 Hostile row 3: an identifier character before the scheme spoofs
/// the allowlist and keeps the `//host/...` run a path candidate.
#[test]
fn identifier_character_before_the_scheme_stays_rejected() {
    let fixture = fixture();
    for command in ["xhttp://host/p", "ahttps://h/x", "xftp://h/p", "1ws://h/x"] {
        let rejection = rejection(command, &fixture.root);
        assert_eq!(rejection.operation, "path reference", "{command}");
    }
}

/// Issue #1310 Hostile row 4: removing the URL never stops the scan of the
/// rest of the line, and the rejection names the second candidate.
#[test]
fn second_path_on_the_same_line_still_rejects() {
    let fixture = fixture();
    let outside = outside(fixture.dir.path());
    for command in [
        format!(r#"python -c "print('http://h/x'); open('{outside}')""#),
        format!("cat http://h/a {outside}"),
        format!("cat https://h/a {outside}"),
    ] {
        let rejection = rejection(&command, &fixture.root);
        assert_eq!(rejection.path, outside, "{command}");
    }
}

/// Issue #1310 Hostile row 5: URL traversal and userinfo stay inside the URL.
/// No filesystem candidate or read target comes from the URL, and a real path
/// elsewhere on the line is still checked.
#[test]
fn url_traversal_produces_no_path_candidate() {
    let fixture = fixture();
    for command in [
        "http://h/../../etc/passwd",
        "http://h/%2e%2e/etc",
        "http://evil@/etc/passwd",
    ] {
        assert!(
            path_confinement_rejection(command, &fixture.root).is_none(),
            "{command}"
        );
    }

    let outside = outside(fixture.dir.path());
    for command in [
        format!("cat http://h/../../etc/passwd {outside}"),
        format!(r#"python -c "print('http://evil@/etc/passwd'); open('{outside}')""#),
    ] {
        let rejection = rejection(&command, &fixture.root);
        assert_eq!(rejection.path, outside, "{command}");
    }
}

/// Issue #1310 Hostile row 6: the existing required rejections keep rejecting.
/// The `echo` half of the row is pinned by the candidate test in
/// `src/tools/bash.rs`: bare `echo` operands are data words (Issue #930), so
/// the second spelling is only observable at the candidate level.
#[test]
fn existing_required_rejections_stay_rejected() {
    let fixture = fixture();
    for command in [
        "cat </outside/route.ts",
        r#"python -c "paths=['/outside/route.ts']""#,
        "cat ]/outside/route.ts",
        "/root/.ssh",
        "</tag>",
        "Unit('/s')",
    ] {
        let rejection = rejection(command, &fixture.root);
        assert_eq!(rejection.operation, "path reference", "{command}");
    }
}
