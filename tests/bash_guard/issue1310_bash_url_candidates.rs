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

/// Issue #1310 Hostile row 5, revised by round 5: a literal `..` path segment
/// fails the strict URL grammar, so the candidate is kept and rejected (the
/// stricter direction). `%2e%2e` is URL text, not a dot segment, and stays
/// allowed. A real path elsewhere on the line is still checked.
#[test]
fn url_traversal_is_rejected_but_percent_encoding_stays_url_text() {
    let fixture = fixture();
    assert!(
        path_confinement_rejection("http://h/%2e%2e/etc", &fixture.root).is_none(),
        "percent-encoded dots are URL text"
    );

    for (command, expected) in [
        ("http://h/../../etc/passwd", "//h/../../etc/passwd"),
        ("http://h/a/../b", "//h/a/../b"),
        ("http://h/./x", "//h/./x"),
    ] {
        let rejection = rejection(command, &fixture.root);
        assert_eq!(rejection.path, expected, "{command}");
    }

    let outside = outside(fixture.dir.path());
    for command in [
        format!("cat http://h/../../etc/passwd {outside}"),
        format!(r#"python -c "print('http://h/../../etc/passwd'); open('{outside}')""#),
    ] {
        let rejection = rejection(&command, &fixture.root);
        assert_eq!(rejection.path, "//h/../../etc/passwd", "{command}");
    }
}

/// Issue #1310 review B1: a character outside the narrow URL set ends the
/// URL authority, and the rest of the line is still scanned. Before the fix
/// the whole candidate (including the path after `;`, `=`, `:`, `&`, or `|`)
/// was dropped.
#[test]
fn url_terminators_do_not_swallow_the_following_path() {
    let fixture = fixture();
    for command in [
        "sh -c 'echo http://h/x;f=/outside/secret;cat $f'",
        "PYTHONPATH=http://h/x:/outside/lib python3 app.py",
        "sh -c 'echo http://h/x;/outside/script'",
        "sh -c 'echo http://h/x&&/outside/script'",
        "sh -c 'echo http://h/x|/outside/script'",
        "VAR=http://h/x:$HOME:/outside/lib python3 app.py",
    ] {
        assert!(
            path_confinement_rejection(command, &fixture.root).is_some(),
            "{command}"
        );
    }
}

/// Issue #1310 round 5: userinfo without a host fails the strict grammar, so
/// the whole spelling stays a base path candidate and rejects.
#[test]
fn url_userinfo_without_a_host_stays_rejected() {
    let fixture = fixture();
    let outside = outside(fixture.dir.path());
    for (command, expected) in [
        (
            format!("http://evil@{outside}"),
            format!("//evil@{outside}"),
        ),
        (
            "http://evil@/etc/passwd".to_string(),
            "//evil@/etc/passwd".to_string(),
        ),
        (
            "http://user:pass@/outside/secret".to_string(),
            "//user:pass@/outside/secret".to_string(),
        ),
    ] {
        let rejection = rejection(&command, &fixture.root);
        assert_eq!(rejection.path, expected, "{command}");
    }
}

/// Issue #1310 review B2: a scheme spelled with non-ASCII characters is not a
/// URL and must not panic in the byte-offset comparison.
#[test]
fn unicode_scheme_spellings_stay_rejected_without_panicking() {
    let fixture = fixture();
    for command in [
        "Ｈttp://host/x",
        "hтtp://host/x",
        "あws://host/x",
        "日本語://host/x",
    ] {
        let rejection = rejection(command, &fixture.root);
        assert_eq!(rejection.operation, "path reference", "{command}");
    }
}

/// Issue #1310 review N1/N2: a scheme extension (a preceding `+`, `-`, `.`,
/// or `/`) and a host that is empty or does not start with an ASCII
/// alphanumeric character keep rejecting. `http://?a` is a shell glob word:
/// the read guard judges the whole relative word (allowed, as on the base), so
/// its "keep the candidate" requirement is pinned by the unit test in
/// `src/tools/bash.rs`.
#[test]
fn scheme_extensions_and_empty_hosts_stay_rejected() {
    let fixture = fixture();
    for command in [
        "git+https://h/x",
        "x-http://h/p",
        "a.http://h/p",
        "foo/http://h/p",
        "http://:80/etc/passwd",
        "http://@/etc/passwd",
        "http://#a",
        "http://",
    ] {
        let rejection = rejection(command, &fixture.root);
        assert_eq!(rejection.operation, "path reference", "{command}");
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

/// Issue #1310 review R1: every `/` after a URL in the same token is checked,
/// even when `{`, `$`, `:`, `?`, `#`, `@`, `,`, or `\` comes first.
#[test]
fn url_remainder_paths_stay_rejected() {
    let fixture = fixture();
    for command in [
        "bash -c 'cat http://h/x{,/outside/s}'",
        "sh -c 'cat http://h/x$IFS/outside/s'",
        "sh -c 'cat http://h/x${IFS}/outside/s'",
        "VAR=http://h/x${IFS}/outside/s",
        "sh -c 'echo https://example.com:8080/x;/outside/script'",
        "sh -c 'echo https://example.com/x?a=1;/outside/script'",
        "sh -c 'echo https://example.com/x#frag;/outside/script'",
        "http://user:pass@example.com;/outside/script",
        "http://h/x;true;/outside/script",
        "http://h/x\\;/outside/script",
        "http://user:pass@/outside/secret",
        "http://h:80/x,/outside/s",
    ] {
        assert!(
            path_confinement_rejection(command, &fixture.root).is_some(),
            "{command}"
        );
    }
}

/// Issue #1310 review R2: the candidate after a URL ends at its own delimiter,
/// so a `/usr`, `/bin`, or `/tmp` prefix cannot admit the outside path that
/// follows it.
#[test]
fn url_remnant_system_prefixes_do_not_swallow_the_following_path() {
    let fixture = fixture();
    for command in [
        "PYTHONPATH=http://h/x:/usr/lib:/outside/lib python3 app.py",
        "sh -c 'echo http://h/x;/bin/true;f=/outside/secret;cat $f'",
        "sh -c 'echo http://h/x;/tmp/a;/outside/secret'",
    ] {
        let rejection = rejection(command, &fixture.root);
        assert_eq!(rejection.operation, "path reference", "{command}");
    }
}

/// Issue #1310 Antigravity non-blockers: a `file:` URL still names a path, and
/// a scheme preceded by `_` is not a URL.
#[test]
fn file_urls_and_underscore_schemes_stay_rejected() {
    let fixture = fixture();
    for command in ["file://host/outside", "_http://h/x"] {
        let rejection = rejection(command, &fixture.root);
        assert_eq!(rejection.operation, "path reference", "{command}");
    }
}

/// Issue #1310 round 4: a candidate after a URL ends only at a shell
/// separator. `\ ? { } $ " ' [ ]` stay path text, so `/\outside` can no longer
/// be truncated to `/` and admitted by the root allowance.
#[test]
fn url_remnants_are_not_truncated_to_the_root() {
    let fixture = fixture();
    for command in [
        "sh -c 'echo http://h/x;cat</\\outside/\\secret'",
        "sh -c 'echo http://h/x;cat$IFS/\\outside/\\secret'",
        r#"echo "echo http://h/x;cat$IFS/\outside/\secret" | sh"#,
        "sh -c 'echo http://h/x;cat</?utside/?ecret'",
        "bash -c 'echo http://h/x;cat$IFS/{outside,outside}/{secret,secret}'",
        "sh -c 'echo http://h/x;cat</${X}outside/${X}secret'",
        r#"sh -c 'echo http://h/x;cat</"outside"/"secret"'"#,
        "sh -c 'echo http://h/x;cat</[o]utside/[s]ecret'",
    ] {
        assert!(
            path_confinement_rejection(command, &fixture.root).is_some(),
            "{command}"
        );
    }
}

/// Issue #1310 round 4 non-blockers: the character after a host must be `/`
/// or a URL end; `_` and `~` keep the whole spelling a normal path candidate.
#[test]
fn host_extensions_stay_rejected() {
    let fixture = fixture();
    for command in ["http://h_foo/outside/s", "http://h~foo/outside/s"] {
        let rejection = rejection(command, &fixture.root);
        assert_eq!(rejection.operation, "path reference", "{command}");
    }
}

/// Issue #1310 round 5: the two new bypass shapes (a system prefix after
/// `$IFS`/quotes, and a `/` truncated before `, ; & | : =`) keep the base URL
/// candidate and reject.
#[test]
fn new_url_tail_forms_stay_rejected() {
    let fixture = fixture();
    for command in [
        "sh -c 'echo http://h/x;cat$IFS/usr/x$IFS/outside/secret'",
        "sh -c 'echo http://h/x;/tmp/a\"/outside/s\"'",
        "sh -c 'echo http://h/x;s=/;cat$IFS${s}outside${s}secret'",
        "bash -c 'echo http://h/x;cat$IFS{/,x}outside{/,x}secret'",
    ] {
        assert!(
            path_confinement_rejection(command, &fixture.root).is_some(),
            "{command}"
        );
    }
}
