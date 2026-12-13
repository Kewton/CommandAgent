//! Fixture writes that stay out of this process (Issue #1045).
//!
//! A test that writes an executable here and then execs it can fail with
//! `ETXTBSY` on Linux: while the descriptor the write opened is still open,
//! another test thread forks, the child inherits that descriptor, and it stays
//! open across the child's exec of the same file. Staging through a separate
//! process keeps the writing descriptor out of this process, the shape
//! `copy_a_program_elsewhere` uses in
//! `src/tools/profile_tools/isolation/linux/kernel_tests.rs` (Issue #1025).
//!
//! One helper stages both the contents and the mode, and one copies a file that
//! is already there. A failed stage or copy is never swallowed: it panics with
//! the child's status and stderr, so a fixture that was not written names
//! itself instead of failing later at exec time.

// A test binary includes this module for the helpers it uses; the others are
// legitimately unused there.
#![allow(
    dead_code,
    reason = "each test binary includes this module for the helpers it uses"
)]

use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

/// Writes `contents` to `path` when given and sets `path`'s `mode` (octal text
/// such as `"755"`, passed to `chmod`), both in a child `sh`. A directory gets
/// a mode only, with `None`.
///
/// The child has ended before this returns, so no descriptor open for writing
/// on `path` ever lives in this process. A non-zero child status panics with
/// the status and the child's stderr.
pub fn stage(path: &Path, contents: Option<&str>, mode: &str) {
    let mut child = Command::new("/bin/sh")
        .arg("-c")
        .arg(
            "set -e\n\
             if [ \"${WRITE-}\" = 1 ]; then cat > \"$TARGET\"; fi\n\
             chmod -- \"$MODE\" \"$TARGET\"",
        )
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("TARGET", path)
        .env("MODE", mode)
        .env("WRITE", if contents.is_some() { "1" } else { "0" })
        .stdin(if contents.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|error| panic!("stage {}: cannot start /bin/sh: {error}", path.display()));
    if let Some(contents) = contents {
        let mut stdin = child
            .stdin
            .take()
            .expect("stage pipes stdin when contents are given");
        if let Err(error) = stdin.write_all(contents.as_bytes())
            && error.kind() != std::io::ErrorKind::BrokenPipe
        {
            // A broken pipe is the child that stopped reading (its `cat` or
            // `chmod` failed first); its status and stderr below are the failure
            // to report. Any other write error closes the pipe, stops and reaps
            // the child, then panics: no running or zombie child is left behind.
            drop(stdin);
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "stage {}: cannot write the fixture contents: {error}",
                path.display()
            );
        }
    }
    let output = child.wait_with_output().unwrap_or_else(|error| {
        panic!("stage {}: cannot wait for /bin/sh: {error}", path.display())
    });
    assert!(
        output.status.success(),
        "stage {} with mode {mode} failed: {}; stderr: {}",
        path.display(),
        output.status,
        String::from_utf8_lossy(&output.stderr).trim_end()
    );
}

/// Copies `source` to `target` in a child process, so no descriptor open for
/// writing on `target` lives in this process. The destination's parent must
/// exist, as `std::fs::copy` requires.
///
/// A non-zero child status panics with the status and the child's stderr. On a
/// platform without `ETXTBSY` the copy is made here instead.
pub fn copy(source: &Path, target: &Path) {
    #[cfg(unix)]
    {
        let output = Command::new("/bin/cp")
            .arg("--")
            .arg(source)
            .arg(target)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .unwrap_or_else(|error| {
                panic!(
                    "copy {} to {}: cannot start /bin/cp: {error}",
                    source.display(),
                    target.display()
                )
            });
        assert!(
            output.status.success(),
            "copy {} to {} failed: {}; stderr: {}",
            source.display(),
            target.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim_end()
        );
        // `cp` creates the file under the process umask; `std::fs::copy` keeps
        // the source mode exactly, so restore it here.
        let permissions = std::fs::metadata(source)
            .unwrap_or_else(|error| panic!("copy {}: cannot stat: {error}", source.display()))
            .permissions();
        std::fs::set_permissions(target, permissions).unwrap_or_else(|error| {
            panic!("copy {}: cannot set permissions: {error}", target.display())
        });
    }
    #[cfg(not(unix))]
    {
        // `ETXTBSY` is a Unix failure; the copy stays in this process here.
        let bytes = std::fs::read(source)
            .unwrap_or_else(|error| panic!("copy {}: cannot read: {error}", source.display()));
        let permissions = std::fs::metadata(source)
            .unwrap_or_else(|error| panic!("copy {}: cannot stat: {error}", source.display()))
            .permissions();
        std::fs::write(target, bytes)
            .unwrap_or_else(|error| panic!("copy {}: cannot write: {error}", target.display()));
        std::fs::set_permissions(target, permissions).unwrap_or_else(|error| {
            panic!("copy {}: cannot set permissions: {error}", target.display())
        });
    }
}
