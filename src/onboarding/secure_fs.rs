//! Unix file operations shared by the onboarding writers.
//!
//! Every path is reached from an opened base directory (`HOME` or the
//! canonical workspace root) with `openat`/`fstatat` and no symlink followed.
//! New files are built in a same-directory temporary file, synced, and placed
//! with a no-replace rename so an existing file is never overwritten.

#![cfg(unix)]

use std::ffi::{CStr, CString};
use std::fmt;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use crate::sensitive_data::MAX_DOTENV_BYTES;

pub(crate) const COMMANDAGENT_DIR: &CStr = c".commandagent";

#[derive(Debug)]
pub(crate) struct Refusal {
    message: String,
}

impl Refusal {
    fn new(path: &Path, reason: &str) -> Self {
        Self {
            message: format!("{}: {reason}", path.display()),
        }
    }

    fn for_name(path: &Path, reason: &str) -> Self {
        Self::new(path, reason)
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for Refusal {}

type WriteFn = fn(RawFd, &[u8]) -> io::Result<()>;
type RenameFn = fn(RawFd, &CStr, &CStr) -> io::Result<()>;

#[derive(Clone, Copy, Default)]
pub(crate) struct CreateOps {
    pub(crate) write: Option<WriteFn>,
    pub(crate) rename: Option<RenameFn>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CreateOutcome {
    Created,
    AlreadyExists,
    Unsupported,
}

fn cstring_path(path: &Path) -> Result<CString, Refusal> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| Refusal::new(path, "path contains a NUL byte"))
}

pub(crate) fn open_base(base: &Path) -> Result<OwnedFd, Refusal> {
    if base.as_os_str().is_empty() || !base.is_absolute() {
        return Err(Refusal::new(
            base,
            "base directory must be an absolute path",
        ));
    }
    let name = cstring_path(base)?;
    // SAFETY: `name` is a NUL-terminated path and `open` takes no other pointers.
    let fd = unsafe {
        libc::open(
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(Refusal::new(base, "could not open the base directory"));
    }
    // SAFETY: `fd` was just returned by `open` and is owned here once.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

pub(crate) fn open_existing_commandagent_dir(
    base: &Path,
    base_fd: RawFd,
) -> Result<Option<OwnedFd>, Refusal> {
    let dir_path = base.join(".commandagent");
    // SAFETY: an all-zero `stat` is a valid plain-data value.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `base_fd` is open, `COMMANDAGENT_DIR` is NUL-terminated, and `stat` is writable.
    let result = unsafe {
        libc::fstatat(
            base_fd,
            COMMANDAGENT_DIR.as_ptr(),
            &raw mut stat,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if result != 0 {
        if io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT) {
            return Ok(None);
        }
        return Err(Refusal::new(
            &dir_path,
            "could not inspect the .commandagent directory",
        ));
    }
    if stat.st_mode & libc::S_IFMT == libc::S_IFLNK {
        return Err(Refusal::new(&dir_path, ".commandagent is a symlink"));
    }
    if stat.st_mode & libc::S_IFMT != libc::S_IFDIR {
        return Err(Refusal::new(&dir_path, ".commandagent is not a directory"));
    }
    // SAFETY: `base_fd` is open and `COMMANDAGENT_DIR` is a valid NUL-terminated path.
    let fd = unsafe {
        libc::openat(
            base_fd,
            COMMANDAGENT_DIR.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(Refusal::new(
            &dir_path,
            ".commandagent is a symlink or not a directory",
        ));
    }
    // SAFETY: `fd` was just returned by `openat` and is owned here once.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    check_directory(&fd, &dir_path)?;
    Ok(Some(fd))
}

pub(crate) fn open_or_create_commandagent_dir(
    base: &Path,
    base_fd: RawFd,
) -> Result<(OwnedFd, bool), Refusal> {
    let dir_path = base.join(".commandagent");
    // SAFETY: `base_fd` is open and `COMMANDAGENT_DIR` is NUL-terminated.
    let made = unsafe { libc::mkdirat(base_fd, COMMANDAGENT_DIR.as_ptr(), 0o700) };
    let created = if made == 0 {
        true
    } else {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::EEXIST) {
            false
        } else {
            return Err(Refusal::new(
                &dir_path,
                "could not create the .commandagent directory",
            ));
        }
    };
    // SAFETY: `base_fd` is open and `COMMANDAGENT_DIR` is a valid NUL-terminated path.
    let fd = unsafe {
        libc::openat(
            base_fd,
            COMMANDAGENT_DIR.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(Refusal::new(
            &dir_path,
            ".commandagent is a symlink or not a directory",
        ));
    }
    // SAFETY: `fd` was just returned by `openat` and is owned here once.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    check_directory(&fd, &dir_path)?;
    if created {
        // SAFETY: `fd` is an open directory descriptor.
        if unsafe { libc::fchmod(fd.as_raw_fd(), 0o700) } != 0 {
            return Err(Refusal::new(
                &dir_path,
                "could not set the .commandagent directory mode",
            ));
        }
    }
    Ok((fd, created))
}

fn check_directory(fd: &OwnedFd, path: &Path) -> Result<(), Refusal> {
    // SAFETY: an all-zero `stat` is a valid plain-data value.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is open and `stat` is writable.
    if unsafe { libc::fstat(fd.as_raw_fd(), &raw mut stat) } != 0 {
        return Err(Refusal::new(path, "could not inspect the directory"));
    }
    if stat.st_mode & libc::S_IFMT != libc::S_IFDIR {
        return Err(Refusal::new(path, "is not a directory"));
    }
    // SAFETY: `geteuid` takes no pointers and cannot fail.
    let euid = unsafe { libc::geteuid() };
    if stat.st_uid != euid {
        return Err(Refusal::new(path, "is not owned by the current user"));
    }
    if stat.st_mode & 0o022 != 0 {
        return Err(Refusal::new(path, "is writable by group or others"));
    }
    Ok(())
}

/// Open an existing final name after checking it without following symlinks.
/// `Ok(None)` means the name is absent. With `private`, the file must also be
/// inaccessible to group and others and have a single hard link.
pub(crate) fn open_existing(
    dir_fd: RawFd,
    name: &CStr,
    path: &Path,
    private: bool,
) -> Result<Option<OwnedFd>, Refusal> {
    // SAFETY: an all-zero `stat` is a valid plain-data value.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `dir_fd` is open, `name` is NUL-terminated, and `stat` is writable.
    let result = unsafe {
        libc::fstatat(
            dir_fd,
            name.as_ptr(),
            &raw mut stat,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if result != 0 {
        if io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT) {
            return Ok(None);
        }
        return Err(Refusal::for_name(path, "could not inspect the file"));
    }
    match stat.st_mode & libc::S_IFMT {
        libc::S_IFLNK => return Err(Refusal::for_name(path, "is a symlink")),
        libc::S_IFREG => {}
        _ => return Err(Refusal::for_name(path, "is not a regular file")),
    }
    // SAFETY: `dir_fd` is open and `name` is a valid NUL-terminated path.
    let fd = unsafe {
        libc::openat(
            dir_fd,
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(Refusal::for_name(path, "could not open the file"));
    }
    // SAFETY: `fd` was just returned by `openat` and is owned here once.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    check_existing_file(&fd, path, private)?;
    Ok(Some(fd))
}

fn check_existing_file(fd: &OwnedFd, path: &Path, private: bool) -> Result<(), Refusal> {
    // SAFETY: an all-zero `stat` is a valid plain-data value.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is open and `stat` is writable.
    if unsafe { libc::fstat(fd.as_raw_fd(), &raw mut stat) } != 0 {
        return Err(Refusal::for_name(path, "could not inspect the file"));
    }
    if stat.st_mode & libc::S_IFMT != libc::S_IFREG {
        return Err(Refusal::for_name(path, "is not a regular file"));
    }
    // SAFETY: `geteuid` takes no pointers and cannot fail.
    let euid = unsafe { libc::geteuid() };
    if stat.st_uid != euid {
        return Err(Refusal::for_name(path, "is not owned by the current user"));
    }
    if private {
        if stat.st_mode & 0o077 != 0 {
            return Err(Refusal::for_name(
                path,
                "is accessible by group or others; use mode 0600",
            ));
        }
        if stat.st_nlink != 1 {
            return Err(Refusal::for_name(path, "has more than one hard link"));
        }
    }
    Ok(())
}

pub(crate) fn read_bounded(fd: &OwnedFd, path: &Path) -> Result<Vec<u8>, Refusal> {
    let mut bytes = Vec::with_capacity(8192);
    let mut buffer = [0u8; 8192];
    while bytes.len() <= MAX_DOTENV_BYTES {
        let room = MAX_DOTENV_BYTES + 1 - bytes.len();
        let want = room.min(buffer.len());
        // SAFETY: `fd` is open and `buffer` is writable for `want` bytes.
        let count = unsafe { libc::read(fd.as_raw_fd(), buffer.as_mut_ptr().cast(), want) };
        match count {
            count if count > 0 => bytes.extend_from_slice(&buffer[..count as usize]),
            0 => break,
            _ if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted => {}
            _ => return Err(Refusal::for_name(path, "could not read the existing file")),
        }
    }
    Ok(bytes)
}

struct TempGuard {
    dir_fd: RawFd,
    name: CString,
    armed: bool,
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        if self.armed {
            // SAFETY: `dir_fd` is open and `name` is a valid NUL-terminated path.
            unsafe { libc::unlinkat(self.dir_fd, self.name.as_ptr(), 0) };
        }
    }
}

fn fsync_retry(fd: RawFd) -> io::Result<()> {
    loop {
        // SAFETY: `fd` is an open descriptor and takes no pointer.
        if unsafe { libc::fsync(fd) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return Err(error);
    }
}

fn default_write(fd: RawFd, bytes: &[u8]) -> io::Result<()> {
    let mut written = 0;
    while written < bytes.len() {
        let pending = &bytes[written..];
        // SAFETY: `pending` is readable for this many bytes and `fd` is open for writing.
        let answer = unsafe { libc::write(fd, pending.as_ptr().cast(), pending.len()) };
        if answer > 0 {
            written += answer as usize;
            continue;
        }
        if answer == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "write returned zero bytes",
            ));
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return Err(error);
    }
    fsync_retry(fd)
}

fn sync_directory(dir_fd: RawFd) -> io::Result<()> {
    fsync_retry(dir_fd)
}

/// Create a brand-new file with mode 0600 without replacing an existing name.
pub(crate) fn create_new_file(
    dir_fd: RawFd,
    final_name: &CStr,
    path: &Path,
    bytes: &[u8],
    ops: &CreateOps,
) -> Result<CreateOutcome, Refusal> {
    let final_text = final_name
        .to_str()
        .map_err(|_| Refusal::for_name(path, "name is not valid text"))?;
    let temp_text = format!(".{final_text}.tmp-{}", uuid::Uuid::now_v7().simple());
    let temp_name = CString::new(temp_text.as_str())
        .map_err(|_| Refusal::for_name(path, "name contains a NUL byte"))?;
    // SAFETY: `dir_fd` is open and `temp_name` is a valid NUL-terminated path.
    let fd = unsafe {
        libc::openat(
            dir_fd,
            temp_name.as_ptr(),
            libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_WRONLY,
            libc::c_uint::from(0o600_u16),
        )
    };
    if fd < 0 {
        return Err(Refusal::for_name(path, "could not create a temporary file"));
    }
    let guard = TempGuard {
        dir_fd,
        name: temp_name.clone(),
        armed: true,
    };
    // SAFETY: `fd` was just returned by `openat` and is owned here once.
    let file = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: `file` is open and takes no pointer.
    if unsafe { libc::fchmod(file.as_raw_fd(), 0o600) } != 0 {
        return Err(Refusal::for_name(
            path,
            "could not set the temporary file mode",
        ));
    }
    let write = ops.write.unwrap_or(default_write);
    if write(file.as_raw_fd(), bytes).is_err() {
        return Err(Refusal::for_name(
            path,
            "could not write the temporary file",
        ));
    }
    drop(file);
    let rename = ops.rename.unwrap_or(rename_noreplace);
    match rename(dir_fd, &temp_name, final_name) {
        Ok(()) => {
            let mut guard = guard;
            guard.armed = false;
            let _ = sync_directory(dir_fd);
            Ok(CreateOutcome::Created)
        }
        Err(error)
            if error.kind() == io::ErrorKind::AlreadyExists
                || error.raw_os_error() == Some(libc::EEXIST) =>
        {
            drop(guard);
            Ok(CreateOutcome::AlreadyExists)
        }
        Err(_) => {
            drop(guard);
            Ok(CreateOutcome::Unsupported)
        }
    }
}

#[cfg(target_os = "macos")]
fn rename_noreplace(dir_fd: RawFd, from: &CStr, to: &CStr) -> io::Result<()> {
    // SAFETY: both names are NUL-terminated and `dir_fd` is an open descriptor.
    let result = unsafe {
        libc::renameatx_np(
            dir_fd,
            from.as_ptr(),
            dir_fd,
            to.as_ptr(),
            libc::RENAME_EXCL,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn rename_noreplace(dir_fd: RawFd, from: &CStr, to: &CStr) -> io::Result<()> {
    // SAFETY: both names are NUL-terminated and `dir_fd` is an open descriptor.
    let result = unsafe {
        libc::renameat2(
            dir_fd,
            from.as_ptr(),
            dir_fd,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(any(target_os = "macos", all(target_os = "linux", target_env = "gnu"))))]
fn rename_noreplace(_dir_fd: RawFd, _from: &CStr, _to: &CStr) -> io::Result<()> {
    Err(io::Error::from_raw_os_error(libc::ENOSYS))
}
