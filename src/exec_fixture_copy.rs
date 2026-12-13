//! A fixture copy for tests: contents and mode, staged in a child process.
//!
//! `fs::copy` leaves the destination's bytes written by this process, so a
//! descriptor open for writing can reach a child forked by another test thread
//! and an exec of the destination can fail with `ETXTBSY` (Issue #1045). This
//! copies through the shared `stage` helper in `tests/support/exec_fixture.rs`
//! instead, and carries the source's permission bits over, as `fs::copy` does.

use std::path::Path;

/// Copies `source` to `target` with the source's permission bits, in a child
/// `sh`.
pub(crate) fn copy_via_stage(source: &Path, target: &Path) {
    let contents = std::fs::read_to_string(source)
        .unwrap_or_else(|error| panic!("copy {}: cannot read it: {error}", source.display()));
    let metadata = std::fs::metadata(source)
        .unwrap_or_else(|error| panic!("copy {}: cannot stat it: {error}", source.display()));
    crate::exec_fixture::stage(target, Some(&contents), &mode_text(&metadata));
}

#[cfg(unix)]
fn mode_text(metadata: &std::fs::Metadata) -> String {
    use std::os::unix::fs::PermissionsExt as _;
    format!("{:o}", metadata.permissions().mode() & 0o7777)
}

#[cfg(not(unix))]
fn mode_text(_metadata: &std::fs::Metadata) -> String {
    "644".to_string()
}
