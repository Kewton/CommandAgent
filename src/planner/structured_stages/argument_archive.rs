//! A committed stage call's arguments, kept where a compacted conversation cannot reach them
//! (Issue #1182).
//!
//! A seal records `arguments_sha256` in the ledger. The conversation the call came from is
//! compacted under `context_budget`, so the tool call whose bytes that digest covers can leave
//! `session.json`. This module writes those bytes to a content-addressed file beside
//! `ledger.json`, so a later audit can compare the two without the conversation.
//!
//! A file is `arguments/<arguments_sha256>.json` under the ledger's own directory and holds the
//! exact bytes the digest was taken over: `sha256(file) == arguments_sha256`. A call that carries
//! a registered secret value is not written; its file then holds only the digest and a `withheld`
//! mark. Nothing here is ever removed, and the same digest never rewrites a file.

use std::io::{ErrorKind, Write};

use serde::Serialize;

use super::state_location::{ChildKind, PinnedDirectory};

/// The directory beside `ledger.json` that holds the arguments.
pub(crate) const ARGUMENTS_LEAF: &str = "arguments";

/// The same bound the ledger file has. The bytes are already bounded by the descriptor's
/// `max_input_bytes`; this only keeps one file from being larger than a record.
const MAX_ARGUMENT_BYTES: u64 = 8 << 20;

/// The bytes one committed call was judged by, or the fact that they were withheld.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CommittedArguments<'a> {
    pub(crate) sha256: &'a str,
    pub(crate) bytes: &'a [u8],
    /// A registered secret value was found in `bytes`. Only the digest is written.
    pub(crate) withheld: bool,
}

#[derive(Serialize)]
struct Withheld<'a> {
    arguments_sha256: &'a str,
    withheld: bool,
}

/// A plain hex digest is the only name this makes: no other spelling can lead out of the leaf.
fn is_hex_digest(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Writes one committed call's arguments beside the ledger, if nothing is there yet. The caller
/// holds the ledger's lock, so this meets `ledger.json`'s writes one at a time, and treats a
/// failure as the call's honest failure. Every operation is relative to the pinned directory
/// descriptor; no path is resolved again.
pub(crate) fn write(
    directory: &PinnedDirectory,
    committed: &CommittedArguments<'_>,
) -> std::io::Result<()> {
    if !is_hex_digest(committed.sha256) {
        return Err(std::io::Error::from(ErrorKind::InvalidInput));
    }
    match directory.mkdir_child(ARGUMENTS_LEAF, 0o700) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    // A link or any non-directory in the leaf's place is not the directory this writes.
    let leaf = directory
        .open_child_directory(ARGUMENTS_LEAF)
        .map_err(|_| std::io::Error::from(ErrorKind::InvalidInput))?;
    // The record's files are owner-only; make an existing directory so too.
    leaf.chmod(0o700)?;
    let target = format!("{}.json", committed.sha256);
    match leaf.child_kind(&target)? {
        Some(ChildKind::Regular) => return Ok(()),
        Some(_) => return Err(std::io::Error::from(ErrorKind::InvalidInput)),
        None => {}
    }
    let content = if committed.withheld {
        serde_json::to_vec(&Withheld {
            arguments_sha256: committed.sha256,
            withheld: true,
        })
        .map_err(|_| std::io::Error::from(ErrorKind::InvalidData))?
    } else {
        if committed.bytes.len() as u64 > MAX_ARGUMENT_BYTES {
            return Err(std::io::Error::from(ErrorKind::InvalidInput));
        }
        committed.bytes.to_vec()
    };
    // Temporary, fsync, rename, fsync of the directory: the same way the record is kept, and the
    // same owner-only permissions. Only the lock holder writes, so one temporary name is enough.
    let temporary = format!("{}.json.tmp", committed.sha256);
    let mut file = leaf.open_child(
        &temporary,
        libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_NOFOLLOW | libc::O_NONBLOCK,
        0o600,
    )?;
    file.write_all(&content)?;
    file.sync_all()?;
    drop(file);
    leaf.rename_child(&temporary, &target)?;
    leaf.sync()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::super::receipt::sha256_hex;
    use super::{ARGUMENTS_LEAF, CommittedArguments, write};
    use crate::planner::structured_stages::state_location::PinnedDirectory;

    const SECRET: &str = "fake-dummy-credential-1182-not-a-real-key";

    fn directory() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    fn pinned(directory: &std::path::Path) -> PinnedDirectory {
        PinnedDirectory::open_test_directory(directory).unwrap()
    }

    fn file_in(directory: &std::path::Path, name: &str) -> std::path::PathBuf {
        directory.join(ARGUMENTS_LEAF).join(format!("{name}.json"))
    }

    fn every_argument_file(directory: &std::path::Path) -> Vec<(String, Vec<u8>)> {
        let leaf = directory.join(ARGUMENTS_LEAF);
        let mut files = std::fs::read_dir(&leaf).map_or_else(
            |_| Vec::new(),
            |entries| {
                entries
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| {
                        path.extension()
                            .is_some_and(|extension| extension == "json")
                    })
                    .collect::<Vec<_>>()
            },
        );
        files.sort();
        files
            .into_iter()
            .map(|path| {
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                (name, std::fs::read(path).unwrap())
            })
            .collect()
    }

    #[test]
    fn the_file_holds_the_exact_bytes_its_digest_covers() {
        let directory = directory();
        let bytes = b"{\"mode\":\"good\"}";
        let digest = sha256_hex(bytes);
        write(
            &pinned(directory.path()),
            &CommittedArguments {
                sha256: &digest,
                bytes,
                withheld: false,
            },
        )
        .unwrap();

        let file = file_in(directory.path(), &digest);
        let kept = std::fs::read(&file).unwrap();
        assert_eq!(kept, bytes, "the bytes are kept as they are");
        assert_eq!(
            sha256_hex(&kept),
            digest,
            "sha256(file) == arguments_sha256"
        );
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(directory.path().join(ARGUMENTS_LEAF))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }

    #[test]
    fn the_same_digest_never_rewrites_the_file() {
        let directory = directory();
        let bytes = b"{\"mode\":\"good\"}";
        let digest = sha256_hex(bytes);
        let committed = |bytes: &'static [u8]| CommittedArguments {
            sha256: &digest,
            bytes,
            withheld: false,
        };
        write(&pinned(directory.path()), &committed(bytes)).unwrap();
        // A later call naming the same digest keeps the first file, whatever it brings.
        write(
            &pinned(directory.path()),
            &committed(b"{\"mode\":\"other\"}"),
        )
        .unwrap();
        assert_eq!(
            std::fs::read(file_in(directory.path(), &digest)).unwrap(),
            bytes
        );
    }

    #[test]
    fn a_withheld_call_writes_only_its_digest_and_never_the_secret() {
        let directory = directory();
        let bytes = format!("{{\"note\":\"{SECRET}\"}}").into_bytes();
        let digest = sha256_hex(&bytes);
        write(
            &pinned(directory.path()),
            &CommittedArguments {
                sha256: &digest,
                bytes: &bytes,
                withheld: true,
            },
        )
        .unwrap();

        let kept = std::fs::read(file_in(directory.path(), &digest)).unwrap();
        let record: serde_json::Value = serde_json::from_slice(&kept).unwrap();
        assert_eq!(record["arguments_sha256"], digest);
        assert_eq!(record["withheld"], true);
        assert_ne!(
            sha256_hex(&kept),
            digest,
            "only the mark is kept, not the bytes"
        );
        for (_, content) in every_argument_file(directory.path()) {
            assert!(
                !String::from_utf8_lossy(&content).contains(SECRET),
                "a secret value reached an argument file"
            );
        }
    }

    #[test]
    fn an_existing_directory_with_another_mode_is_made_owner_only() {
        let directory = directory();
        let leaf = directory.path().join(ARGUMENTS_LEAF);
        std::fs::create_dir(&leaf).unwrap();
        // A mode with no exec bit, so this line is not the isolation ratchet's R3: any mode the
        // create did not set is what the write must correct.
        std::fs::set_permissions(&leaf, std::fs::Permissions::from_mode(0o644)).unwrap();
        let bytes = b"{\"mode\":\"good\"}";
        let digest = sha256_hex(bytes);
        write(
            &pinned(directory.path()),
            &CommittedArguments {
                sha256: &digest,
                bytes,
                withheld: false,
            },
        )
        .unwrap();
        assert_eq!(
            std::fs::metadata(&leaf).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    #[test]
    fn a_name_that_is_not_a_hex_digest_is_refused() {
        let directory = directory();
        let refused = write(
            &pinned(directory.path()),
            &CommittedArguments {
                sha256: "../escape",
                bytes: b"{}",
                withheld: false,
            },
        );
        assert!(refused.is_err());
        assert!(!directory.path().join(ARGUMENTS_LEAF).exists());
    }
}
