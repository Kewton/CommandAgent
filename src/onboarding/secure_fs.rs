//! Unix file operations shared by the onboarding writers.
//!
//! Every path is reached from an opened base directory (`HOME` or the
//! canonical workspace root) with `openat`/`fstatat` and no symlink followed.
//! New files are built in a same-directory temporary file, synced, and placed
//! with a no-replace rename so an existing file is never overwritten.

#![cfg(unix)]

use std::ffi::{CStr, CString, OsStr};
use std::fmt;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::sensitive_data::MAX_DOTENV_BYTES;

pub(crate) const COMMANDAGENT_DIR: &CStr = c".commandagent";

pub(crate) const ATOMIC_SWAP_SUPPORTED: bool = cfg!(any(
    target_os = "macos",
    all(target_os = "linux", target_env = "gnu")
));

#[derive(Debug)]
pub(crate) struct Refusal {
    message: String,
    wrote: bool,
    retained: Option<PathBuf>,
}

impl Refusal {
    fn new(path: &Path, reason: &str) -> Self {
        Self {
            message: format!("{}: {reason}", path.display()),
            wrote: false,
            retained: None,
        }
    }

    fn for_name(path: &Path, reason: &str) -> Self {
        Self::new(path, reason)
    }

    pub(crate) fn plain(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            wrote: false,
            retained: None,
        }
    }

    pub(crate) fn wrote(&self) -> bool {
        self.wrote
    }

    pub(crate) fn retained(&self) -> Option<&Path> {
        self.retained.as_deref()
    }

    fn after_write(message: String, retained: Option<PathBuf>) -> Self {
        Self {
            message,
            wrote: true,
            retained,
        }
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

pub(crate) fn open_existing_named_dir(
    base_fd: RawFd,
    name: &CStr,
    dir_path: &Path,
) -> Result<Option<OwnedFd>, Refusal> {
    // SAFETY: an all-zero `stat` is a valid plain-data value.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `base_fd` is open, `name` is NUL-terminated, and `stat` is writable.
    let result = unsafe {
        libc::fstatat(
            base_fd,
            name.as_ptr(),
            &raw mut stat,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if result != 0 {
        if io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT) {
            return Ok(None);
        }
        return Err(Refusal::new(dir_path, "could not inspect the directory"));
    }
    if stat.st_mode & libc::S_IFMT == libc::S_IFLNK {
        return Err(Refusal::new(dir_path, "is a symlink"));
    }
    if stat.st_mode & libc::S_IFMT != libc::S_IFDIR {
        return Err(Refusal::new(dir_path, "is not a directory"));
    }
    // SAFETY: `base_fd` is open and `name` is a valid NUL-terminated path.
    let fd = unsafe {
        libc::openat(
            base_fd,
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(Refusal::new(dir_path, "is a symlink or not a directory"));
    }
    // SAFETY: `fd` was just returned by `openat` and is owned here once.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    check_directory(&fd, dir_path)?;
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

type SwapFn = fn(RawFd, &CStr, &CStr) -> io::Result<()>;
type UnlinkFn = fn(RawFd, &CStr, i32) -> io::Result<()>;
type ScanFn = fn(RawFd, &Path, &[u8]) -> Result<Option<PathBuf>, Refusal>;

#[derive(Default)]
pub(crate) struct ReplaceOps<'a> {
    pub(crate) write: Option<WriteFn>,
    pub(crate) swap: Option<SwapFn>,
    pub(crate) unlink: Option<UnlinkFn>,
    pub(crate) scan: Option<ScanFn>,
    pub(crate) before_lock: Option<&'a dyn Fn()>,
    pub(crate) before_verify: Option<&'a dyn Fn()>,
    pub(crate) before_retire: Option<&'a dyn Fn()>,
    pub(crate) before_second_swap: Option<&'a dyn Fn()>,
}

fn unlink_name(dir_fd: RawFd, name: &CStr, flags: i32) -> io::Result<()> {
    // SAFETY: `dir_fd` is open and `name` is a valid NUL-terminated path.
    if unsafe { libc::unlinkat(dir_fd, name.as_ptr(), flags) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Snapshot {
    pub(crate) dev: libc::dev_t,
    pub(crate) ino: libc::ino_t,
    pub(crate) mode: libc::mode_t,
    pub(crate) bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Build {
    Write(Vec<u8>),
    Changed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReplaceOutcome {
    Replaced { tightened: bool },
    Changed,
    Unsupported,
}

fn stat_at(dir_fd: RawFd, name: &CStr, path: &Path) -> Result<Option<libc::stat>, Refusal> {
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
    Ok(Some(stat))
}

fn fstat_fd(fd: RawFd, path: &Path) -> Result<libc::stat, Refusal> {
    // SAFETY: an all-zero `stat` is a valid plain-data value.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is open and `stat` is writable.
    if unsafe { libc::fstat(fd, &raw mut stat) } != 0 {
        return Err(Refusal::for_name(path, "could not inspect the file"));
    }
    Ok(stat)
}

fn check_owner_and_mode(stat: &libc::stat, path: &Path) -> Result<(), Refusal> {
    // SAFETY: `geteuid` takes no pointers and cannot fail.
    let euid = unsafe { libc::geteuid() };
    if stat.st_uid != euid {
        return Err(Refusal::for_name(path, "is not owned by the current user"));
    }
    if stat.st_nlink != 1 {
        return Err(Refusal::for_name(path, "has more than one hard link"));
    }
    if stat.st_mode & 0o022 != 0 {
        return Err(Refusal::for_name(path, "is writable by group or others"));
    }
    Ok(())
}

/// Read an existing regular file without following symlinks and refuse anything
/// that is not safe to replace: symlink, FIFO, directory, another owner's file,
/// more than one hard link, group/other-writable, or more than 1 MiB.
/// `Ok(None)` means the name is absent.
pub(crate) fn read_existing_regular(
    dir_fd: RawFd,
    name: &CStr,
    path: &Path,
) -> Result<Option<Snapshot>, Refusal> {
    let Some(stat) = stat_at(dir_fd, name, path)? else {
        return Ok(None);
    };
    if stat.st_mode & libc::S_IFMT == libc::S_IFLNK {
        return Err(Refusal::for_name(path, "is a symlink"));
    }
    if stat.st_mode & libc::S_IFMT != libc::S_IFREG {
        return Err(Refusal::for_name(path, "is not a regular file"));
    }
    check_owner_and_mode(&stat, path)?;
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
    let opened = fstat_fd(fd.as_raw_fd(), path)?;
    if opened.st_dev != stat.st_dev || opened.st_ino != stat.st_ino {
        return Err(Refusal::for_name(path, "changed while opening"));
    }
    if opened.st_mode & libc::S_IFMT != libc::S_IFREG {
        return Err(Refusal::for_name(path, "is not a regular file"));
    }
    check_owner_and_mode(&opened, path)?;
    let bytes = read_bounded(&fd, path)?;
    if bytes.len() > MAX_DOTENV_BYTES {
        return Err(Refusal::for_name(path, "exceeds the 1 MiB size limit"));
    }
    Ok(Some(Snapshot {
        dev: opened.st_dev,
        ino: opened.st_ino,
        mode: opened.st_mode,
        bytes,
    }))
}

fn lock_exclusive(dir_fd: RawFd, dir_path: &Path) -> Result<(), Refusal> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        // SAFETY: `dir_fd` is an open descriptor and `flock` takes no pointers.
        let result = unsafe { libc::flock(dir_fd, libc::LOCK_EX | libc::LOCK_NB) };
        if result == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        let errno = error.raw_os_error().unwrap_or(0);
        if error.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        let would_block = errno == libc::EWOULDBLOCK || errno == libc::EAGAIN;
        if would_block {
            if std::time::Instant::now() >= deadline {
                return Err(Refusal::new(
                    dir_path,
                    "could not lock the directory for saving within 5 seconds",
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
            continue;
        }
        return Err(Refusal::new(
            dir_path,
            "could not lock the directory for saving",
        ));
    }
}

struct FlockGuard {
    dir_fd: RawFd,
}

impl Drop for FlockGuard {
    fn drop(&mut self) {
        // SAFETY: `dir_fd` is the descriptor locked by `flock` in `lock_exclusive`.
        let _ = unsafe { libc::flock(self.dir_fd, libc::LOCK_UN) };
    }
}

#[cfg(target_os = "macos")]
unsafe fn errno_ptr() -> *mut libc::c_int {
    // SAFETY: `__error` returns the thread-local errno pointer.
    unsafe { libc::__error() }
}

#[cfg(target_os = "linux")]
unsafe fn errno_ptr() -> *mut libc::c_int {
    // SAFETY: `__errno_location` returns the thread-local errno pointer.
    unsafe { libc::__errno_location() }
}

fn temp_prefix(final_text: &str) -> Vec<u8> {
    format!(".{final_text}.tmp-").into_bytes()
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn scan_temp_leftovers(
    dir_fd: RawFd,
    dir_path: &Path,
    prefix: &[u8],
) -> Result<Option<PathBuf>, Refusal> {
    // SAFETY: `dir_fd` is open and `c"."` is a valid NUL-terminated path.
    let fd = unsafe {
        libc::openat(
            dir_fd,
            c".".as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(Refusal::new(dir_path, "could not scan the directory"));
    }
    // SAFETY: `fd` is an open directory descriptor; `fdopendir` takes it on success.
    let directory = unsafe { libc::fdopendir(fd) };
    if directory.is_null() {
        // SAFETY: `fd` is still open because `fdopendir` failed.
        unsafe { libc::close(fd) };
        return Err(Refusal::new(dir_path, "could not scan the directory"));
    }
    let mut leftover = None;
    loop {
        // SAFETY: this libc provides thread-local errno; the pointer is writable.
        unsafe { *errno_ptr() = 0 };
        // SAFETY: `directory` is an open directory stream.
        let entry = unsafe { libc::readdir(directory) };
        if entry.is_null() {
            // SAFETY: this libc provides thread-local errno.
            let errno = unsafe { *errno_ptr() };
            if errno != 0 {
                // SAFETY: `directory` was returned by `fdopendir` and is owned here.
                unsafe { libc::closedir(directory) };
                return Err(Refusal::new(dir_path, "could not scan the directory"));
            }
            break;
        }
        // SAFETY: `readdir` returned a valid entry whose `d_name` is NUL-terminated.
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        let bytes = name.to_bytes();
        if bytes.starts_with(prefix) {
            leftover = Some(dir_path.join(OsStr::from_bytes(bytes)));
        }
    }
    // SAFETY: `directory` was returned by `fdopendir` and is owned here.
    unsafe { libc::closedir(directory) };
    Ok(leftover)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn scan_temp_leftovers(
    _dir_fd: RawFd,
    dir_path: &Path,
    _prefix: &[u8],
) -> Result<Option<PathBuf>, Refusal> {
    Err(Refusal::new(dir_path, "could not scan the directory"))
}

fn unsupported_errno(errno: i32) -> bool {
    errno == libc::ENOSYS
        || errno == libc::EINVAL
        || errno == libc::ENOTSUP
        || errno == libc::EOPNOTSUPP
}

#[cfg(target_os = "macos")]
fn swap_names(dir_fd: RawFd, from: &CStr, to: &CStr) -> io::Result<()> {
    // SAFETY: both names are NUL-terminated and `dir_fd` is an open descriptor.
    let result = unsafe {
        libc::renameatx_np(
            dir_fd,
            from.as_ptr(),
            dir_fd,
            to.as_ptr(),
            libc::RENAME_SWAP,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn swap_names(dir_fd: RawFd, from: &CStr, to: &CStr) -> io::Result<()> {
    // SAFETY: both names are NUL-terminated and `dir_fd` is an open descriptor.
    let result = unsafe {
        libc::renameat2(
            dir_fd,
            from.as_ptr(),
            dir_fd,
            to.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(any(target_os = "macos", all(target_os = "linux", target_env = "gnu"))))]
fn swap_names(_dir_fd: RawFd, _from: &CStr, _to: &CStr) -> io::Result<()> {
    Err(io::Error::from_raw_os_error(libc::ENOSYS))
}

enum TempVerify {
    Match,
    Mismatch,
}

fn verify_regular(
    dir_fd: RawFd,
    name: &CStr,
    path: &Path,
    dev: libc::dev_t,
    ino: libc::ino_t,
    bytes: Option<&[u8]>,
) -> TempVerify {
    let Ok(Some(stat)) = stat_at(dir_fd, name, path) else {
        return TempVerify::Mismatch;
    };
    if stat.st_mode & libc::S_IFMT != libc::S_IFREG
        || stat.st_dev != dev
        || stat.st_ino != ino
        || check_owner_and_mode(&stat, path).is_err()
    {
        return TempVerify::Mismatch;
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
        return TempVerify::Mismatch;
    }
    // SAFETY: `fd` was just returned by `openat` and is owned here once.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let Ok(opened) = fstat_fd(fd.as_raw_fd(), path) else {
        return TempVerify::Mismatch;
    };
    if opened.st_mode & libc::S_IFMT != libc::S_IFREG
        || opened.st_dev != dev
        || opened.st_ino != ino
        || check_owner_and_mode(&opened, path).is_err()
    {
        return TempVerify::Mismatch;
    }
    let Ok(read) = read_bounded(&fd, path) else {
        return TempVerify::Mismatch;
    };
    if read.len() > MAX_DOTENV_BYTES {
        return TempVerify::Mismatch;
    }
    if let Some(expected) = bytes
        && read != expected
    {
        return TempVerify::Mismatch;
    }
    TempVerify::Match
}

fn retire_temp_with_new_bytes(
    dir_fd: RawFd,
    temp_name: &CStr,
    temp_path: &Path,
    temp_dev: libc::dev_t,
    temp_ino: libc::ino_t,
    new_bytes: &[u8],
    ops: &ReplaceOps<'_>,
) -> Result<ReplaceOutcome, Refusal> {
    match verify_regular(
        dir_fd,
        temp_name,
        temp_path,
        temp_dev,
        temp_ino,
        Some(new_bytes),
    ) {
        TempVerify::Match => {}
        TempVerify::Mismatch => {
            return Err(Refusal::after_write(
                format!(
                    "config.toml was restored to the previous file; another file remains at {}",
                    temp_path.display()
                ),
                Some(temp_path.to_path_buf()),
            ));
        }
    }
    let unlink = ops.unlink.unwrap_or(unlink_name);
    if unlink(dir_fd, temp_name, 0).is_err() {
        return Err(Refusal::after_write(
            format!(
                "config.toml was restored to the previous file; could not remove {}",
                temp_path.display()
            ),
            Some(temp_path.to_path_buf()),
        ));
    }
    let _ = sync_directory(dir_fd);
    Ok(ReplaceOutcome::Changed)
}

#[allow(
    clippy::too_many_arguments,
    reason = "carries the verified swap state from the first swap to the restore"
)]
fn revert_swap(
    dir_fd: RawFd,
    name: &CStr,
    path: &Path,
    temp_name: &CStr,
    temp_path: &Path,
    temp_dev: libc::dev_t,
    temp_ino: libc::ino_t,
    new_bytes: &[u8],
    ops: &ReplaceOps<'_>,
) -> Result<ReplaceOutcome, Refusal> {
    let final_stat = match stat_at(dir_fd, name, path) {
        Ok(Some(stat)) => stat,
        Ok(None) => {
            return Err(Refusal::after_write(
                format!(
                    "another process removed config.toml while saving; nothing was deleted; the previous file remains at {}",
                    temp_path.display()
                ),
                Some(temp_path.to_path_buf()),
            ));
        }
        Err(_) => {
            return Err(Refusal::after_write(
                format!(
                    "config.toml could not be inspected while restoring; nothing was deleted; the previous file remains at {}",
                    temp_path.display()
                ),
                Some(temp_path.to_path_buf()),
            ));
        }
    };
    if final_stat.st_dev != temp_dev || final_stat.st_ino != temp_ino {
        return Err(Refusal::after_write(
            format!(
                "another process replaced config.toml while saving; nothing was deleted; the previous file remains at {}",
                temp_path.display()
            ),
            Some(temp_path.to_path_buf()),
        ));
    }
    if let Some(hook) = ops.before_second_swap {
        hook();
    }
    let swap = ops.swap.unwrap_or(swap_names);
    if let Err(error) = swap(dir_fd, temp_name, name) {
        let _ = error;
        return Err(Refusal::after_write(
            format!(
                "config.toml keeps the new content; the previous file remains at {}",
                temp_path.display()
            ),
            Some(temp_path.to_path_buf()),
        ));
    }
    retire_temp_with_new_bytes(
        dir_fd, temp_name, temp_path, temp_dev, temp_ino, new_bytes, ops,
    )
}

/// Replace an existing regular file atomically, keeping every failure mode from
/// deleting a file the user or another process owns.
pub(crate) fn replace_existing_file<F>(
    dir_fd: RawFd,
    name: &CStr,
    path: &Path,
    build_new: F,
    ops: &ReplaceOps<'_>,
) -> Result<ReplaceOutcome, Refusal>
where
    F: FnOnce(&Snapshot) -> Result<Build, Refusal>,
{
    let dir_path = path.parent().unwrap_or(path);
    if let Some(hook) = ops.before_lock {
        hook();
    }
    lock_exclusive(dir_fd, dir_path)?;
    let _flock = FlockGuard { dir_fd };
    let final_text = name
        .to_str()
        .map_err(|_| Refusal::for_name(path, "name is not valid text"))?;
    let prefix = temp_prefix(final_text);
    let scan = ops.scan.unwrap_or(scan_temp_leftovers);
    if let Some(leftover) = scan(dir_fd, dir_path, &prefix)? {
        return Err(Refusal::new(
            dir_path,
            &format!("a previous save left a file behind: {}", leftover.display()),
        ));
    }
    let Some(snapshot) = read_existing_regular(dir_fd, name, path)? else {
        return Ok(ReplaceOutcome::Changed);
    };
    let new_bytes = match build_new(&snapshot)? {
        Build::Changed => return Ok(ReplaceOutcome::Changed),
        Build::Write(bytes) => bytes,
    };
    if new_bytes.len() > MAX_DOTENV_BYTES {
        return Err(Refusal::for_name(
            path,
            "new content exceeds the 1 MiB size limit",
        ));
    }
    let current = stat_at(dir_fd, name, path)?;
    match current {
        Some(stat) if stat.st_dev == snapshot.dev && stat.st_ino == snapshot.ino => {}
        _ => return Ok(ReplaceOutcome::Changed),
    }
    let temp_text = format!(".{final_text}.tmp-{}", uuid::Uuid::now_v7().simple());
    let temp_name = CString::new(temp_text.as_str())
        .map_err(|_| Refusal::for_name(path, "name contains a NUL byte"))?;
    let temp_path = dir_path.join(&temp_text);
    // SAFETY: `dir_fd` is open and `temp_name` is a valid NUL-terminated path.
    let temp_fd = unsafe {
        libc::openat(
            dir_fd,
            temp_name.as_ptr(),
            libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_WRONLY,
            libc::c_uint::from(0o600_u16),
        )
    };
    if temp_fd < 0 {
        return Err(Refusal::for_name(path, "could not create a temporary file"));
    }
    let mut guard = TempGuard {
        dir_fd,
        name: temp_name.clone(),
        armed: true,
    };
    // SAFETY: `temp_fd` was just returned by `openat` and is owned here once.
    let temp_file = unsafe { OwnedFd::from_raw_fd(temp_fd) };
    // SAFETY: `temp_file` is open and takes no pointer.
    if unsafe { libc::fchmod(temp_file.as_raw_fd(), 0o600) } != 0 {
        return Err(Refusal::for_name(
            path,
            "could not set the temporary file mode",
        ));
    }
    let temp_stat = fstat_fd(temp_file.as_raw_fd(), &temp_path)?;
    let temp_dev = temp_stat.st_dev;
    let temp_ino = temp_stat.st_ino;
    let write = ops.write.unwrap_or(default_write);
    if write(temp_file.as_raw_fd(), &new_bytes).is_err()
        || fsync_retry(temp_file.as_raw_fd()).is_err()
    {
        return Err(Refusal::for_name(
            path,
            "could not write the temporary file",
        ));
    }
    drop(temp_file);
    let swap = ops.swap.unwrap_or(swap_names);
    match swap(dir_fd, &temp_name, name) {
        Ok(()) => {
            guard.armed = false;
        }
        Err(error) => {
            let errno = error.raw_os_error().unwrap_or(0);
            if errno == libc::ENOENT {
                return Ok(ReplaceOutcome::Changed);
            }
            if unsupported_errno(errno) {
                return Ok(ReplaceOutcome::Unsupported);
            }
            return Err(Refusal::for_name(
                path,
                "could not swap the config file; nothing was written",
            ));
        }
    }
    if let Some(hook) = ops.before_verify {
        hook();
    }
    let final_check = match stat_at(dir_fd, name, path) {
        Ok(Some(stat))
            if stat.st_dev == temp_dev
                && stat.st_ino == temp_ino
                && stat.st_mode & libc::S_IFMT == libc::S_IFREG =>
        {
            true
        }
        Ok(_) => false,
        Err(_) => false,
    };
    if !final_check {
        let outcome = revert_swap(
            dir_fd, name, path, &temp_name, &temp_path, temp_dev, temp_ino, &new_bytes, ops,
        )?;
        return Ok(outcome);
    }
    match verify_regular(
        dir_fd,
        &temp_name,
        &temp_path,
        snapshot.dev,
        snapshot.ino,
        Some(&snapshot.bytes),
    ) {
        TempVerify::Match => {}
        TempVerify::Mismatch => {
            let outcome = revert_swap(
                dir_fd, name, path, &temp_name, &temp_path, temp_dev, temp_ino, &new_bytes, ops,
            )?;
            return Ok(outcome);
        }
    }
    if let Some(hook) = ops.before_retire {
        hook();
    }
    let recheck = stat_at(dir_fd, &temp_name, &temp_path).ok().flatten();
    let final_recheck = stat_at(dir_fd, name, path).ok().flatten();
    let temp_still_snapshot = recheck.is_some_and(|stat| {
        stat.st_dev == snapshot.dev
            && stat.st_ino == snapshot.ino
            && stat.st_mode & libc::S_IFMT == libc::S_IFREG
            && check_owner_and_mode(&stat, &temp_path).is_ok()
    });
    let final_still_new = final_recheck.is_some_and(|stat| {
        stat.st_dev == temp_dev
            && stat.st_ino == temp_ino
            && stat.st_mode & libc::S_IFMT == libc::S_IFREG
    });
    if !final_still_new {
        let outcome = revert_swap(
            dir_fd, name, path, &temp_name, &temp_path, temp_dev, temp_ino, &new_bytes, ops,
        )?;
        return Ok(outcome);
    }
    if !temp_still_snapshot {
        return Err(Refusal::after_write(
            format!(
                "config.toml has the new content; the previous file could not be re-verified and may remain at {}",
                temp_path.display()
            ),
            Some(temp_path.to_path_buf()),
        ));
    }
    let unlink = ops.unlink.unwrap_or(unlink_name);
    if unlink(dir_fd, &temp_name, 0).is_err() {
        return Err(Refusal::after_write(
            format!(
                "config.toml has the new content; the previous file remains at {}",
                temp_path.display()
            ),
            Some(temp_path.to_path_buf()),
        ));
    }
    let _ = sync_directory(dir_fd);
    Ok(ReplaceOutcome::Replaced {
        tightened: snapshot.mode & 0o077 != 0,
    })
}

#[cfg(test)]
mod replace_tests {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{DirBuilderExt, FileTypeExt};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier};

    use super::*;

    fn chmod_path(path: &Path, mode: libc::mode_t) {
        let name = CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: `name` is a NUL-terminated path and `chmod` takes no other pointers.
        let result = unsafe { libc::chmod(name.as_ptr(), mode) };
        assert_eq!(result, 0, "chmod {} failed", path.display());
    }

    struct Fixture {
        temp: tempfile::TempDir,
        dir: OwnedFd,
        dir_path: PathBuf,
        path: PathBuf,
    }

    impl Fixture {
        fn new(initial: &str) -> Self {
            let temp = tempfile::tempdir().unwrap();
            let dir_path = temp.path().join(".commandagent");
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&dir_path)
                .unwrap();
            let path = dir_path.join("config.toml");
            std::fs::write(&path, initial).unwrap();
            chmod_path(&path, 0o600);
            let base = open_base(temp.path()).unwrap();
            let dir = open_existing_named_dir(base.as_raw_fd(), COMMANDAGENT_DIR, &dir_path)
                .unwrap()
                .unwrap();
            Self {
                temp,
                dir,
                dir_path,
                path,
            }
        }

        fn dir_fd(&self) -> RawFd {
            self.dir.as_raw_fd()
        }

        fn left_temps(&self) -> Vec<PathBuf> {
            std::fs::read_dir(&self.dir_path)
                .unwrap()
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.path())
                .filter(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with(".config.toml.tmp-"))
                })
                .collect()
        }

        fn replace(&self, bytes: &[u8], ops: &ReplaceOps<'_>) -> Result<ReplaceOutcome, Refusal> {
            replace_existing_file(
                self.dir_fd(),
                c"config.toml",
                &self.path,
                |_snapshot| Ok(Build::Write(bytes.to_vec())),
                ops,
            )
        }
    }

    fn swap_fail(error: i32) -> SwapFn {
        fn fail(_dir: RawFd, _from: &CStr, _to: &CStr) -> io::Result<()> {
            Err(io::Error::from_raw_os_error(libc::EACCES))
        }
        match error {
            code if code == libc::EINVAL => {
                fn einval(_dir: RawFd, _from: &CStr, _to: &CStr) -> io::Result<()> {
                    Err(io::Error::from_raw_os_error(libc::EINVAL))
                }
                einval
            }
            code if code == libc::ENOSYS => {
                fn enosys(_dir: RawFd, _from: &CStr, _to: &CStr) -> io::Result<()> {
                    Err(io::Error::from_raw_os_error(libc::ENOSYS))
                }
                enosys
            }
            code if code == libc::EOPNOTSUPP => {
                fn eopnotsupp(_dir: RawFd, _from: &CStr, _to: &CStr) -> io::Result<()> {
                    Err(io::Error::from_raw_os_error(libc::EOPNOTSUPP))
                }
                eopnotsupp
            }
            code if code == libc::ENOENT => {
                fn enoent(_dir: RawFd, _from: &CStr, _to: &CStr) -> io::Result<()> {
                    Err(io::Error::from_raw_os_error(libc::ENOENT))
                }
                enoent
            }
            _ => fail,
        }
    }

    #[test]
    fn a_symlink_commandagent_directory_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let real = temp.path().join("real");
        std::fs::create_dir_all(&real).unwrap();
        let link = temp.path().join(".commandagent");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let base = open_base(temp.path()).unwrap();
        let error = open_existing_named_dir(base.as_raw_fd(), COMMANDAGENT_DIR, &link).unwrap_err();
        assert!(error.to_string().contains("symlink"), "{error}");
    }

    #[test]
    fn replaces_content_tightens_mode_and_removes_the_temporary_file() {
        let fixture = Fixture::new("old");
        chmod_path(&fixture.path, 0o644);
        let outcome = fixture.replace(b"new\n", &ReplaceOps::default()).unwrap();
        assert_eq!(outcome, ReplaceOutcome::Replaced { tightened: true });
        assert_eq!(std::fs::read(&fixture.path).unwrap(), b"new\n");
        assert!(fixture.left_temps().is_empty());
        // SAFETY: an all-zero `stat` is a valid plain-data value.
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        let name = CString::new(fixture.path.as_os_str().as_bytes()).unwrap();
        // SAFETY: `name` is a NUL-terminated path and `stat` is writable.
        assert_eq!(unsafe { libc::stat(name.as_ptr(), &raw mut stat) }, 0);
        assert_eq!(stat.st_mode & 0o777, 0o600);
    }

    #[test]
    fn refuses_unsafe_existing_files_without_writing() {
        let fixture = Fixture::new("old");
        std::fs::write(&fixture.path, "old").unwrap();
        std::fs::remove_file(&fixture.path).unwrap();
        std::os::unix::fs::symlink("elsewhere", &fixture.path).unwrap();
        let error = fixture.replace(b"new", &ReplaceOps::default()).unwrap_err();
        assert!(!error.wrote(), "{error}");
        assert!(error.to_string().contains("symlink"), "{error}");
        std::fs::remove_file(&fixture.path).unwrap();

        let fixture = Fixture::new("old");
        chmod_path(&fixture.path, 0o664);
        assert!(fixture.replace(b"new", &ReplaceOps::default()).is_err());
        assert_eq!(std::fs::read(&fixture.path).unwrap(), b"old");

        let fixture = Fixture::new("old");
        let hard = fixture.temp.path().join("hard");
        std::fs::hard_link(&fixture.path, &hard).unwrap();
        let error = fixture.replace(b"new", &ReplaceOps::default()).unwrap_err();
        assert!(error.to_string().contains("hard link"), "{error}");
        assert_eq!(std::fs::read(&fixture.path).unwrap(), b"old");

        let fixture = Fixture::new("old");
        std::fs::remove_file(&fixture.path).unwrap();
        let fifo_path = CString::new(fixture.path.as_os_str().as_bytes()).unwrap();
        // SAFETY: `fifo_path` is a NUL-terminated path and mkfifo takes no other pointers.
        assert_eq!(unsafe { libc::mkfifo(fifo_path.as_ptr(), 0o600) }, 0);
        let error = fixture.replace(b"new", &ReplaceOps::default()).unwrap_err();
        assert!(error.to_string().contains("regular file"), "{error}");
    }

    #[test]
    fn refuses_a_configuration_larger_than_one_mebibyte() {
        let fixture = Fixture::new("old");
        let big = vec![b'x'; MAX_DOTENV_BYTES + 1];
        std::fs::write(&fixture.path, &big).unwrap();
        let error = fixture.replace(b"new", &ReplaceOps::default()).unwrap_err();
        assert!(error.to_string().contains("size limit"), "{error}");
    }

    #[test]
    fn a_content_change_after_the_snapshot_reverts_and_keeps_the_external_edit() {
        let fixture = Fixture::new("old");
        let config_path = fixture.path.clone();
        let outcome = replace_existing_file(
            fixture.dir_fd(),
            c"config.toml",
            &fixture.path,
            |_snapshot| {
                std::fs::write(&config_path, "external").unwrap();
                Ok(Build::Write(b"new".to_vec()))
            },
            &ReplaceOps::default(),
        )
        .unwrap();
        assert_eq!(outcome, ReplaceOutcome::Changed);
        assert_eq!(std::fs::read(&fixture.path).unwrap(), b"external");
        assert!(fixture.left_temps().is_empty());
    }

    #[test]
    fn a_replacement_before_the_lock_uses_the_reloaded_bytes() {
        let fixture = Fixture::new("old");
        let hook_path = fixture.path.clone();
        let before_lock = || {
            std::fs::write(&hook_path, "first").unwrap();
        };
        let ops = ReplaceOps {
            before_lock: Some(&before_lock),
            ..ReplaceOps::default()
        };
        let outcome = replace_existing_file(
            fixture.dir_fd(),
            c"config.toml",
            &fixture.path,
            |snapshot| {
                let mut updated = snapshot.bytes.clone();
                updated.extend_from_slice(b"-second");
                Ok(Build::Write(updated))
            },
            &ops,
        )
        .unwrap();
        assert_eq!(outcome, ReplaceOutcome::Replaced { tightened: false });
        assert_eq!(std::fs::read(&fixture.path).unwrap(), b"first-second");
        assert!(fixture.left_temps().is_empty());
    }

    #[test]
    fn a_replacement_before_the_lock_leaves_a_changed_result_when_the_file_is_gone() {
        let fixture = Fixture::new("old");
        let hook_path = fixture.path.clone();
        let before_lock = || {
            std::fs::remove_file(&hook_path).unwrap();
        };
        let ops = ReplaceOps {
            before_lock: Some(&before_lock),
            ..ReplaceOps::default()
        };
        let outcome = fixture.replace(b"new", &ops).unwrap();
        assert_eq!(outcome, ReplaceOutcome::Changed);
        assert!(!fixture.path.exists());
    }

    #[test]
    fn a_temp_content_change_after_the_swap_reverts_to_the_changed_file() {
        let fixture = Fixture::new("old");
        let dir_path = fixture.dir_path.clone();
        let before_verify = || {
            let temp = std::fs::read_dir(&dir_path)
                .unwrap()
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.path())
                .find(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with(".config.toml.tmp-"))
                })
                .unwrap();
            std::fs::write(temp, "changed-in-place").unwrap();
        };
        let ops = ReplaceOps {
            before_verify: Some(&before_verify),
            ..ReplaceOps::default()
        };
        let outcome = fixture.replace(b"new", &ops).unwrap();
        assert_eq!(outcome, ReplaceOutcome::Changed);
        assert_eq!(std::fs::read(&fixture.path).unwrap(), b"changed-in-place");
        assert!(fixture.left_temps().is_empty());
    }

    #[test]
    fn a_hard_link_added_after_the_swap_reverts_as_changed() {
        let fixture = Fixture::new("old");
        let dir_path = fixture.dir_path.clone();
        let hard = fixture.temp.path().join("hard");
        let before_verify = || {
            let temp = std::fs::read_dir(&dir_path)
                .unwrap()
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.path())
                .find(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with(".config.toml.tmp-"))
                })
                .unwrap();
            std::fs::hard_link(temp, &hard).unwrap();
        };
        let ops = ReplaceOps {
            before_verify: Some(&before_verify),
            ..ReplaceOps::default()
        };
        let outcome = fixture.replace(b"new", &ops).unwrap();
        assert_eq!(outcome, ReplaceOutcome::Changed);
        assert_eq!(std::fs::read(&fixture.path).unwrap(), b"old");
    }

    #[test]
    fn a_config_replaced_after_the_swap_is_refused_and_the_original_stays_at_the_temp_path() {
        let fixture = Fixture::new("old");
        let config_path = fixture.path.clone();
        let dir_path = fixture.dir_path.clone();
        let before_verify = || {
            let replacement = dir_path.join("replacement.tmp");
            std::fs::write(&replacement, "third-party").unwrap();
            std::fs::rename(replacement, &config_path).unwrap();
        };
        let ops = ReplaceOps {
            before_verify: Some(&before_verify),
            ..ReplaceOps::default()
        };
        let error = fixture.replace(b"new", &ops).unwrap_err();
        assert!(error.wrote(), "{error}");
        let retained = error.retained().expect("retained temp path");
        assert_eq!(std::fs::read(&fixture.path).unwrap(), b"third-party");
        assert_eq!(std::fs::read(retained).unwrap(), b"old");
    }

    #[test]
    fn a_symlink_at_the_temp_path_is_restored_as_changed() {
        let fixture = Fixture::new("old");
        let dir_path = fixture.dir_path.clone();
        let target = fixture.temp.path().join("symlink-target");
        std::fs::write(&target, "target").unwrap();
        let link_target = target.clone();
        let before_verify = move || {
            let temp = temp_path_in(&dir_path);
            std::fs::remove_file(&temp).unwrap();
            std::os::unix::fs::symlink(&link_target, &temp).unwrap();
        };
        let ops = ReplaceOps {
            before_verify: Some(&before_verify),
            ..ReplaceOps::default()
        };
        let outcome = fixture.replace(b"new", &ops).unwrap();
        assert_eq!(outcome, ReplaceOutcome::Changed);
        let metadata = std::fs::symlink_metadata(&fixture.path).unwrap();
        assert!(metadata.file_type().is_symlink());
        assert_eq!(std::fs::read_link(&fixture.path).unwrap(), target);
        assert!(fixture.left_temps().is_empty());
    }

    #[test]
    fn a_fifo_at_the_temp_path_is_restored_as_changed() {
        let fixture = Fixture::new("old");
        let dir_path = fixture.dir_path.clone();
        let before_verify = move || {
            let temp = temp_path_in(&dir_path);
            std::fs::remove_file(&temp).unwrap();
            let name = CString::new(temp.as_os_str().as_bytes()).unwrap();
            // SAFETY: `name` is a NUL-terminated path and mkfifo takes no other pointers.
            assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        };
        let ops = ReplaceOps {
            before_verify: Some(&before_verify),
            ..ReplaceOps::default()
        };
        let outcome = fixture.replace(b"new", &ops).unwrap();
        assert_eq!(outcome, ReplaceOutcome::Changed);
        let metadata = std::fs::symlink_metadata(&fixture.path).unwrap();
        assert!(metadata.file_type().is_fifo());
        assert!(fixture.left_temps().is_empty());
    }

    #[test]
    fn replacing_config_before_the_second_swap_keeps_the_third_partys_file_and_restores_the_original()
     {
        let fixture = Fixture::new("old");
        let config_path = fixture.path.clone();
        let dir_path = fixture.dir_path.clone();
        let before_second_swap = || {
            let replacement = dir_path.join("replacement.tmp");
            std::fs::write(&replacement, "third-party").unwrap();
            std::fs::rename(replacement, &config_path).unwrap();
        };
        let before_verify_dir = dir_path.clone();
        let hard_link = fixture.temp.path().join("hard-verify");
        let before_verify = move || {
            let temp = std::fs::read_dir(&before_verify_dir)
                .unwrap()
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.path())
                .find(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with(".config.toml.tmp-"))
                })
                .unwrap();
            std::fs::hard_link(temp, &hard_link).unwrap();
        };
        let ops = ReplaceOps {
            before_verify: Some(&before_verify),
            before_second_swap: Some(&before_second_swap),
            ..ReplaceOps::default()
        };
        let error = fixture.replace(b"new", &ops).unwrap_err();
        assert!(error.wrote(), "{error}");
        assert_eq!(std::fs::read(&fixture.path).unwrap(), b"old");
        let retained = error.retained().expect("retained temp path");
        assert_eq!(std::fs::read(retained).unwrap(), b"third-party");
    }

    #[test]
    fn rewriting_config_in_place_before_the_second_swap_keeps_the_previous_file_and_refuses() {
        let fixture = Fixture::new("old");
        let config_path = fixture.path.clone();
        let dir_path = fixture.dir_path.clone();
        let before_second_swap = || {
            std::fs::write(&config_path, "third-party-in-place").unwrap();
        };
        let before_verify = {
            let dir_path = dir_path.clone();
            let hard_link = fixture.temp.path().join("hard-verify-inplace");
            move || {
                let temp = std::fs::read_dir(&dir_path)
                    .unwrap()
                    .filter_map(|entry| entry.ok())
                    .map(|entry| entry.path())
                    .find(|path| {
                        path.file_name()
                            .and_then(|name| name.to_str())
                            .is_some_and(|name| name.starts_with(".config.toml.tmp-"))
                    })
                    .unwrap();
                std::fs::hard_link(temp, &hard_link).unwrap();
            }
        };
        let ops = ReplaceOps {
            before_verify: Some(&before_verify),
            before_second_swap: Some(&before_second_swap),
            ..ReplaceOps::default()
        };
        let error = fixture.replace(b"new", &ops).unwrap_err();
        assert!(error.wrote(), "{error}");
        assert_eq!(std::fs::read(&fixture.path).unwrap(), b"old");
        let retained = error.retained().expect("retained temp path");
        assert_eq!(std::fs::read(retained).unwrap(), b"third-party-in-place");
    }

    #[test]
    fn unsupported_and_retryable_swap_errors_keep_the_original() {
        for errno in [libc::EINVAL, libc::ENOSYS, libc::EOPNOTSUPP] {
            let fixture = Fixture::new("old");
            let ops = ReplaceOps {
                swap: Some(swap_fail(errno)),
                ..ReplaceOps::default()
            };
            assert_eq!(
                fixture.replace(b"new", &ops).unwrap(),
                ReplaceOutcome::Unsupported
            );
            assert_eq!(std::fs::read(&fixture.path).unwrap(), b"old");
            assert!(fixture.left_temps().is_empty());
        }
        let fixture = Fixture::new("old");
        let ops = ReplaceOps {
            swap: Some(swap_fail(libc::ENOENT)),
            ..ReplaceOps::default()
        };
        assert_eq!(
            fixture.replace(b"new", &ops).unwrap(),
            ReplaceOutcome::Changed
        );
        assert_eq!(std::fs::read(&fixture.path).unwrap(), b"old");
        assert!(fixture.left_temps().is_empty());

        let fixture = Fixture::new("old");
        let ops = ReplaceOps {
            swap: Some(swap_fail(libc::EACCES)),
            ..ReplaceOps::default()
        };
        let error = fixture.replace(b"new", &ops).unwrap_err();
        assert!(!error.wrote(), "{error}");
        assert_eq!(std::fs::read(&fixture.path).unwrap(), b"old");
        assert!(fixture.left_temps().is_empty());
    }

    #[test]
    fn a_write_failure_leaves_no_temporary_file() {
        let fixture = Fixture::new("old");
        fn fail_write(_fd: RawFd, _bytes: &[u8]) -> io::Result<()> {
            Err(io::Error::from_raw_os_error(libc::EIO))
        }
        let ops = ReplaceOps {
            write: Some(fail_write),
            ..ReplaceOps::default()
        };
        let error = fixture.replace(b"new", &ops).unwrap_err();
        assert!(!error.wrote(), "{error}");
        assert_eq!(std::fs::read(&fixture.path).unwrap(), b"old");
        assert!(fixture.left_temps().is_empty());
    }

    #[test]
    fn a_previous_temp_leftover_refuses_without_touching_it() {
        let fixture = Fixture::new("old");
        let leftover = fixture.dir_path.join(".config.toml.tmp-leftover");
        std::fs::write(&leftover, "left").unwrap();
        let error = fixture.replace(b"new", &ReplaceOps::default()).unwrap_err();
        assert!(error.to_string().contains("left a file behind"), "{error}");
        assert_eq!(std::fs::read(&fixture.path).unwrap(), b"old");
        assert_eq!(std::fs::read(&leftover).unwrap(), b"left");
    }

    static SECOND_SWAP_CALLS: AtomicUsize = AtomicUsize::new(0);

    fn fail_second_swap(dir_fd: RawFd, from: &CStr, to: &CStr) -> io::Result<()> {
        if SECOND_SWAP_CALLS.fetch_add(1, Ordering::SeqCst) == 0 {
            swap_names(dir_fd, from, to)
        } else {
            Err(io::Error::from_raw_os_error(libc::EIO))
        }
    }

    #[test]
    fn a_failed_second_swap_keeps_the_previous_file_at_the_temp_path() {
        SECOND_SWAP_CALLS.store(0, Ordering::SeqCst);
        let fixture = Fixture::new("old");
        let dir_path = fixture.dir_path.clone();
        let before_verify = move || {
            let temp = std::fs::read_dir(&dir_path)
                .unwrap()
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.path())
                .find(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with(".config.toml.tmp-"))
                })
                .unwrap();
            std::fs::write(temp, "changed").unwrap();
        };
        let ops = ReplaceOps {
            swap: Some(fail_second_swap),
            before_verify: Some(&before_verify),
            ..ReplaceOps::default()
        };
        let error = fixture.replace(b"new", &ops).unwrap_err();
        assert!(error.wrote(), "{error}");
        let retained = error.retained().expect("retained temp path");
        assert_eq!(std::fs::read(&fixture.path).unwrap(), b"new");
        assert_eq!(std::fs::read(retained).unwrap(), b"changed");
    }

    #[test]
    fn two_concurrent_saves_keep_both_changes() {
        let fixture = Fixture::new("base");
        let dir_path = fixture.dir_path.clone();
        let path = fixture.path.clone();
        let barrier = Arc::new(Barrier::new(2));
        std::thread::scope(|scope| {
            let first_barrier = Arc::clone(&barrier);
            let first_dir_path = dir_path.clone();
            let first = scope.spawn(move || {
                let base = open_base(first_dir_path.parent().unwrap()).unwrap();
                let dir =
                    open_existing_named_dir(base.as_raw_fd(), COMMANDAGENT_DIR, &first_dir_path)
                        .unwrap()
                        .unwrap();
                let target = first_dir_path.join("config.toml");
                replace_existing_file(
                    dir.as_raw_fd(),
                    c"config.toml",
                    &target,
                    move |snapshot| {
                        first_barrier.wait();
                        let mut bytes = snapshot.bytes.clone();
                        bytes.extend_from_slice(b"+one");
                        Ok(Build::Write(bytes))
                    },
                    &ReplaceOps::default(),
                )
            });
            let second_barrier = Arc::clone(&barrier);
            let second_dir_path = dir_path.clone();
            let second = scope.spawn(move || {
                let base = open_base(second_dir_path.parent().unwrap()).unwrap();
                let dir =
                    open_existing_named_dir(base.as_raw_fd(), COMMANDAGENT_DIR, &second_dir_path)
                        .unwrap()
                        .unwrap();
                let target = second_dir_path.join("config.toml");
                let before_lock = move || {
                    second_barrier.wait();
                };
                let ops = ReplaceOps {
                    before_lock: Some(&before_lock),
                    ..ReplaceOps::default()
                };
                replace_existing_file(
                    dir.as_raw_fd(),
                    c"config.toml",
                    &target,
                    |snapshot| {
                        let mut bytes = snapshot.bytes.clone();
                        bytes.extend_from_slice(b"+two");
                        Ok(Build::Write(bytes))
                    },
                    &ops,
                )
            });
            assert_eq!(
                first.join().unwrap().unwrap(),
                ReplaceOutcome::Replaced { tightened: false }
            );
            assert_eq!(
                second.join().unwrap().unwrap(),
                ReplaceOutcome::Replaced { tightened: false }
            );
        });
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("+one"), "{content}");
        assert!(content.contains("+two"), "{content}");
        assert_eq!(content.matches('+').count(), 2, "{content}");
        assert!(fixture.left_temps().is_empty());
    }

    fn temp_path_in(dir_path: &Path) -> PathBuf {
        std::fs::read_dir(dir_path)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .find(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(".config.toml.tmp-"))
            })
            .expect("a temporary file was created")
    }

    #[test]
    fn a_recheck_mismatch_before_retiring_keeps_the_previous_file_and_refuses() {
        let fixture = Fixture::new("old");
        let dir_path = fixture.dir_path.clone();
        let hard = fixture.temp.path().join("hard-retire");
        let before_retire = move || {
            let temp = temp_path_in(&dir_path);
            std::fs::hard_link(temp, &hard).unwrap();
        };
        let ops = ReplaceOps {
            before_retire: Some(&before_retire),
            ..ReplaceOps::default()
        };
        let error = fixture.replace(b"new", &ops).unwrap_err();
        assert!(error.wrote(), "{error}");
        assert_eq!(std::fs::read(&fixture.path).unwrap(), b"new");
        let retained = error.retained().expect("retained temp path");
        let temps = fixture.left_temps();
        assert_eq!(temps, vec![retained.to_path_buf()]);
        assert_eq!(std::fs::read(retained).unwrap(), b"old");
        assert!(
            error.to_string().contains(&retained.display().to_string()),
            "{error}"
        );
    }

    fn fail_unlink(_dir_fd: RawFd, _name: &CStr, _flags: i32) -> io::Result<()> {
        Err(io::Error::from_raw_os_error(libc::EIO))
    }

    #[test]
    fn a_step5_unlink_failure_keeps_the_previous_file_and_refuses() {
        let fixture = Fixture::new("old");
        let ops = ReplaceOps {
            unlink: Some(fail_unlink),
            ..ReplaceOps::default()
        };
        let error = fixture.replace(b"new", &ops).unwrap_err();
        assert!(error.wrote(), "{error}");
        assert_eq!(std::fs::read(&fixture.path).unwrap(), b"new");
        let retained = error.retained().expect("retained temp path");
        let temps = fixture.left_temps();
        assert_eq!(temps, vec![retained.to_path_buf()]);
        assert_eq!(std::fs::read(retained).unwrap(), b"old");
        assert!(
            error.to_string().contains(&retained.display().to_string()),
            "{error}"
        );
    }

    #[test]
    fn a_step6_unlink_failure_keeps_the_temporary_file_and_refuses() {
        let fixture = Fixture::new("old");
        let dir_path = fixture.dir_path.clone();
        let hard = fixture.temp.path().join("hard-step6-unlink");
        let before_verify = move || {
            let temp = temp_path_in(&dir_path);
            std::fs::hard_link(temp, &hard).unwrap();
        };
        let ops = ReplaceOps {
            unlink: Some(fail_unlink),
            before_verify: Some(&before_verify),
            ..ReplaceOps::default()
        };
        let error = fixture.replace(b"new", &ops).unwrap_err();
        assert!(error.wrote(), "{error}");
        assert_eq!(std::fs::read(&fixture.path).unwrap(), b"old");
        let retained = error.retained().expect("retained temp path");
        let temps = fixture.left_temps();
        assert_eq!(temps, vec![retained.to_path_buf()]);
        assert_eq!(std::fs::read(retained).unwrap(), b"new");
        assert!(
            error.to_string().contains(&retained.display().to_string()),
            "{error}"
        );
    }

    fn scan_fail_openat(
        _dir_fd: RawFd,
        dir_path: &Path,
        _prefix: &[u8],
    ) -> Result<Option<PathBuf>, Refusal> {
        Err(Refusal::new(
            dir_path,
            "could not scan the directory (openat failed)",
        ))
    }

    fn scan_fail_fdopendir(
        _dir_fd: RawFd,
        dir_path: &Path,
        _prefix: &[u8],
    ) -> Result<Option<PathBuf>, Refusal> {
        Err(Refusal::new(
            dir_path,
            "could not scan the directory (fdopendir failed)",
        ))
    }

    fn scan_fail_readdir(
        _dir_fd: RawFd,
        dir_path: &Path,
        _prefix: &[u8],
    ) -> Result<Option<PathBuf>, Refusal> {
        Err(Refusal::new(
            dir_path,
            "could not scan the directory (readdir failed)",
        ))
    }

    #[test]
    fn a_leftover_scan_failure_refuses_without_writing() {
        let scans: [(&str, ScanFn); 3] = [
            ("openat", scan_fail_openat),
            ("fdopendir", scan_fail_fdopendir),
            ("readdir", scan_fail_readdir),
        ];
        for (name, scan) in scans {
            let fixture = Fixture::new("old");
            let ops = ReplaceOps {
                scan: Some(scan),
                ..ReplaceOps::default()
            };
            let error = fixture.replace(b"new", &ops).unwrap_err();
            assert!(!error.wrote(), "{name}: {error}");
            assert_eq!(std::fs::read(&fixture.path).unwrap(), b"old");
            assert!(
                error.to_string().contains(&format!("{name} failed")),
                "{name}: {error}"
            );
        }
    }

    #[test]
    fn a_directory_config_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let dir_path = temp.path().join(".commandagent");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir_path)
            .unwrap();
        let path = dir_path.join("config.toml");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .unwrap();
        let base = open_base(temp.path()).unwrap();
        let dir = open_existing_named_dir(base.as_raw_fd(), COMMANDAGENT_DIR, &dir_path)
            .unwrap()
            .unwrap();
        let error = replace_existing_file(
            dir.as_raw_fd(),
            c"config.toml",
            &path,
            |_snapshot| Ok(Build::Write(b"new".to_vec())),
            &ReplaceOps::default(),
        )
        .unwrap_err();
        assert!(!error.wrote(), "{error}");
        assert!(error.to_string().contains("regular file"), "{error}");
        assert!(path.is_dir());
    }

    #[test]
    fn a_replacement_during_build_is_changed() {
        let fixture = Fixture::new("old");
        let config_path = fixture.path.clone();
        let dir_path = fixture.dir_path.clone();
        let outcome = replace_existing_file(
            fixture.dir_fd(),
            c"config.toml",
            &fixture.path,
            move |_snapshot| {
                let replacement = dir_path.join("replacement.tmp");
                std::fs::write(&replacement, "third-party").unwrap();
                std::fs::rename(&replacement, &config_path).unwrap();
                Ok(Build::Write(b"new".to_vec()))
            },
            &ReplaceOps::default(),
        )
        .unwrap();
        assert_eq!(outcome, ReplaceOutcome::Changed);
        assert_eq!(std::fs::read(&fixture.path).unwrap(), b"third-party");
        assert!(fixture.left_temps().is_empty());
    }

    #[test]
    fn the_real_scan_refuses_a_non_directory_descriptor() {
        let fixture = Fixture::new("old");
        let file = std::fs::File::open(&fixture.path).unwrap();
        let error = scan_temp_leftovers(file.as_raw_fd(), &fixture.dir_path, b".config.toml.tmp-")
            .unwrap_err();
        assert!(!error.wrote(), "{error}");
        assert!(
            error.to_string().contains("could not scan the directory"),
            "{error}"
        );
        assert_eq!(std::fs::read(&fixture.path).unwrap(), b"old");
    }
}
