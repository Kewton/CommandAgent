//! G4's state directory location check and its pinned directory handle (Issue #989).
//!
//! The shared check in [`super::ledger`] judges the final destination of a state
//! directory after resolving links. G4 additionally refuses a destination whose
//! resolution walks through a directory entry inside the workspace or a cache
//! commands may write: commands of the run can replace that entry, so a link
//! that leads outside now can lead to another empty directory later and hide a
//! saved secret's mark.
//!
//! The check and the pin are one walk from the root descriptor: each component
//! is looked up relative to the directory descriptor already held, symlink
//! targets are read and prepended to the remaining components, and the opened
//! directory identities are compared with the workspace and cache roots. The
//! final directory is opened read-only and returned as a [`PinnedDirectory`];
//! every later lock, ledger file, and argument archive operation goes through
//! that descriptor rather than a path walked again.
//!
//! This module is a leaf: [`super::ledger`] keeps the shared check and calls the
//! G4-only walk and handle from here. G5 has its own ledger and is not touched.
//! The walk is Unix-only; Windows is not supported by this crate.

use std::collections::VecDeque;
use std::ffi::{CString, OsString};
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

use super::ledger::LedgerRefusal;
use crate::tools::os_sandbox::SandboxPolicy;

/// More link expansions than any sane path needs; a cycle or a chain past this
/// is an unresolved location, never a safe one.
const MAX_SYMLINK_JUMPS: usize = 40;

#[cfg(target_os = "linux")]
const ANCESTOR_OPEN_FLAGS: libc::c_int =
    libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
#[cfg(target_os = "macos")]
const ANCESTOR_OPEN_FLAGS: libc::c_int = libc::O_SEARCH | libc::O_NOFOLLOW | libc::O_CLOEXEC;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
const ANCESTOR_OPEN_FLAGS: libc::c_int =
    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

const FINAL_OPEN_FLAGS: libc::c_int =
    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

/// Whether the checked walk may create missing directories owner-only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OpenMode {
    Create,
    NoCreate,
}

fn unavailable() -> LedgerRefusal {
    LedgerRefusal::Unavailable
}

/// The G4-only check for a state directory before any provider call. It uses
/// the no-create walk, so nothing is created by a precheck.
pub(crate) fn check_g4_state_dir(state_dir: &Path, workspace: &Path) -> Result<(), LedgerRefusal> {
    PinnedDirectory::open_checked(state_dir, workspace, OpenMode::NoCreate).map(drop)
}

#[derive(Debug, Clone)]
enum Step {
    Cur,
    Parent,
    Name(OsString),
    /// The end of one link's target, so a missing component still inside that
    /// target is a dangling link rather than a tail to create.
    Marker,
}

fn steps_of(path: &Path) -> Vec<Step> {
    path.components()
        .filter_map(|component| match component {
            Component::CurDir => Some(Step::Cur),
            Component::ParentDir => Some(Step::Parent),
            Component::Normal(name) => Some(Step::Name(name.to_os_string())),
            Component::RootDir | Component::Prefix(_) => None,
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    Symlink,
    Directory,
    Other,
}

fn entry_kind(stat: &libc::stat) -> EntryKind {
    let mode = stat.st_mode as u32;
    let kind = mode & (libc::S_IFMT as u32);
    if kind == (libc::S_IFLNK as u32) {
        EntryKind::Symlink
    } else if kind == (libc::S_IFDIR as u32) {
        EntryKind::Directory
    } else {
        EntryKind::Other
    }
}

fn file_id(file: &File) -> io::Result<(u64, u64)> {
    // SAFETY: an all-zero `stat` is a valid value for this plain C struct.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `file` owns a valid descriptor and `stat` is writable.
    let rc = unsafe { libc::fstat(file.as_raw_fd(), &mut stat) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    #[allow(
        clippy::unnecessary_cast,
        reason = "the width of these fields differs between platforms"
    )]
    Ok((stat.st_dev as u64, stat.st_ino as u64))
}

fn fstatat_nofollow(dir: &File, name: &CString) -> io::Result<libc::stat> {
    // SAFETY: an all-zero `stat` is a valid value for this plain C struct.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `dir` owns a valid directory descriptor, `name` is NUL-terminated,
    // and `stat` is writable and outlives the call.
    let rc = unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            name.as_ptr(),
            &mut stat,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(stat)
}

fn read_link_at(dir: &File, name: &CString) -> io::Result<OsString> {
    let mut buffer = vec![0u8; 256];
    loop {
        // SAFETY: `dir` owns a valid directory descriptor, `name` is
        // NUL-terminated, and the buffer is writable for its length.
        let length = unsafe {
            libc::readlinkat(
                dir.as_raw_fd(),
                name.as_ptr(),
                buffer.as_mut_ptr().cast::<libc::c_char>(),
                buffer.len(),
            )
        };
        if length < 0 {
            return Err(io::Error::last_os_error());
        }
        let length = length as usize;
        if length < buffer.len() {
            buffer.truncate(length);
            return Ok(OsString::from_vec(buffer));
        }
        if buffer.len() >= 64 * 1024 {
            return Err(io::Error::from(ErrorKind::InvalidData));
        }
        let grown = buffer.len() * 2;
        buffer.resize(grown, 0);
    }
}

fn open_dir_at(parent: &File, name: &CString, final_directory: bool) -> io::Result<File> {
    let flags = if final_directory {
        FINAL_OPEN_FLAGS
    } else {
        ANCESTOR_OPEN_FLAGS
    };
    openat_file(parent.as_raw_fd(), name, flags, 0)
}

fn openat_file(dir_fd: RawFd, name: &CString, flags: i32, mode: u32) -> io::Result<File> {
    // SAFETY: the directory descriptor is owned by the caller, and `name` is
    // NUL-terminated and outlives the call. A returned descriptor is transferred
    // to exactly one `File`.
    let fd = unsafe { libc::openat(dir_fd, name.as_ptr(), flags, mode) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `openat` returned a fresh valid descriptor owned here.
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn cache_identities(policy: &SandboxPolicy) -> Vec<(u64, u64)> {
    let caches = &policy.caches;
    let writable = [
        &caches.cargo_registry,
        &caches.cargo_git,
        &caches.cargo_package_cache,
        &caches.npm,
        &caches.pip,
        &caches.playwright,
    ];
    writable
        .into_iter()
        .flatten()
        .filter_map(|root| {
            let canonical = fs::canonicalize(root).unwrap_or_else(|_| root.clone());
            let metadata = fs::metadata(&canonical).ok()?;
            Some((metadata.dev(), metadata.ino()))
        })
        .collect()
}

fn walk_directory(
    state_dir: &Path,
    workspace_id: Option<(u64, u64)>,
    mode: OpenMode,
    cache_ids: &[(u64, u64)],
) -> Result<Option<PinnedDirectory>, LedgerRefusal> {
    let absolute = if state_dir.is_absolute() {
        state_dir.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|_| unavailable())?
            .join(state_dir)
    };
    let root_fd = File::open("/").map_err(|_| unavailable())?;
    let root_id = file_id(&root_fd).map_err(|_| unavailable())?;
    let mut stack: Vec<File> = vec![root_fd.try_clone().map_err(|_| unavailable())?];
    let mut identities: Vec<(u64, u64)> = vec![root_id];
    let mut pending: VecDeque<Step> = VecDeque::from(steps_of(&absolute));
    let mut jumps = 0usize;

    while let Some(step) = pending.pop_front() {
        match step {
            Step::Cur | Step::Marker => {}
            Step::Parent => {
                if stack.len() > 1 {
                    stack.pop();
                    identities.pop();
                }
            }
            Step::Name(name) => {
                let name_c = CString::new(name.as_bytes()).map_err(|_| unavailable())?;
                let mut attempts = 0usize;
                let kind = loop {
                    let current = stack.last().ok_or_else(unavailable)?;
                    match fstatat_nofollow(current, &name_c) {
                        Ok(stat) => {
                            if workspace_id.is_some_and(|workspace| identities.contains(&workspace))
                            {
                                return Err(LedgerRefusal::StateDirInsideWorkspace);
                            }
                            if identities.iter().any(|id| cache_ids.contains(id)) {
                                return Err(LedgerRefusal::StateDirWritableByCommands);
                            }
                            break entry_kind(&stat);
                        }
                        Err(error) if error.kind() == ErrorKind::NotFound => {
                            if pending.iter().any(|step| matches!(step, Step::Marker)) {
                                // A link whose target is missing is not a name yet to be made.
                                return Err(unavailable());
                            }
                            if workspace_id.is_some_and(|workspace| identities.contains(&workspace))
                            {
                                return Err(LedgerRefusal::StateDirInsideWorkspace);
                            }
                            if identities.iter().any(|id| cache_ids.contains(id)) {
                                return Err(LedgerRefusal::StateDirWritableByCommands);
                            }
                            if pending.iter().any(|step| matches!(step, Step::Parent)) {
                                return Err(unavailable());
                            }
                            match mode {
                                OpenMode::NoCreate => return Ok(None),
                                OpenMode::Create => {
                                    attempts += 1;
                                    if attempts > 3 {
                                        return Err(unavailable());
                                    }
                                    // SAFETY: the parent descriptor is open, and `name_c` is
                                    // NUL-terminated.
                                    let created = unsafe {
                                        libc::mkdirat(current.as_raw_fd(), name_c.as_ptr(), 0o700)
                                    };
                                    if created != 0 {
                                        let error = io::Error::last_os_error();
                                        if error.kind() != ErrorKind::AlreadyExists {
                                            return Err(unavailable());
                                        }
                                    }
                                }
                            }
                        }
                        Err(_) => return Err(unavailable()),
                    }
                };
                match kind {
                    EntryKind::Symlink => {
                        jumps += 1;
                        if jumps > MAX_SYMLINK_JUMPS {
                            return Err(unavailable());
                        }
                        #[cfg(test)]
                        test_hook::fire(test_hook::Boundary::BeforeLinkFollow);
                        let current = stack.last().ok_or_else(unavailable)?;
                        let target = read_link_at(current, &name_c).map_err(|_| unavailable())?;
                        let target = PathBuf::from(target);
                        if target.as_os_str().is_empty() {
                            return Err(unavailable());
                        }
                        if target.is_absolute() {
                            stack.clear();
                            stack.push(root_fd.try_clone().map_err(|_| unavailable())?);
                            identities.clear();
                            identities.push(root_id);
                        }
                        let target_steps = steps_of(&target);
                        pending.push_front(Step::Marker);
                        for step in target_steps.into_iter().rev() {
                            pending.push_front(step);
                        }
                    }
                    EntryKind::Directory => {
                        let final_directory = pending
                            .iter()
                            .all(|step| matches!(step, Step::Cur | Step::Marker));
                        let current = stack.last().ok_or_else(unavailable)?;
                        let child = open_dir_at(current, &name_c, final_directory)
                            .map_err(|_| unavailable())?;
                        let id = file_id(&child).map_err(|_| unavailable())?;
                        stack.push(child);
                        identities.push(id);
                        if final_directory {
                            #[cfg(test)]
                            test_hook::fire(test_hook::Boundary::DuringWalk);
                        }
                    }
                    EntryKind::Other => return Err(unavailable()),
                }
            }
        }
    }

    if workspace_id.is_some_and(|workspace| identities.contains(&workspace)) {
        return Err(LedgerRefusal::StateDirInsideWorkspace);
    }
    if identities.iter().any(|id| cache_ids.contains(id)) {
        return Err(LedgerRefusal::StateDirWritableByCommands);
    }
    let current = stack.last().ok_or_else(unavailable)?;
    let dot = CString::new(".").map_err(|_| unavailable())?;
    let final_dir = openat_file(
        current.as_raw_fd(),
        &dot,
        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        0,
    )
    .map_err(|_| unavailable())?;
    #[cfg(test)]
    test_hook::fire(test_hook::Boundary::AfterCheck);
    Ok(Some(PinnedDirectory { dir: final_dir }))
}

/// A directory opened once through the checked walk, then used through its
/// descriptor for every lock, ledger, and argument-archive operation.
#[derive(Debug)]
pub(crate) struct PinnedDirectory {
    dir: File,
}

impl PinnedDirectory {
    /// Walk `state_dir` from `/` through one descriptor chain, check it against
    /// the workspace and writable caches, and pin the final directory. In
    /// [`OpenMode::Create`] missing components are created owner-only inside
    /// the same walk; [`OpenMode::NoCreate`] creates nothing and returns `None`
    /// when a plain missing tail remains.
    pub(crate) fn open_checked(
        state_dir: &Path,
        workspace: &Path,
        mode: OpenMode,
    ) -> Result<Option<Self>, LedgerRefusal> {
        let policy = SandboxPolicy::new(workspace, workspace);
        Self::open_checked_with_policy(state_dir, workspace, mode, &policy)
    }

    fn open_checked_with_policy(
        state_dir: &Path,
        workspace: &Path,
        mode: OpenMode,
        policy: &SandboxPolicy,
    ) -> Result<Option<Self>, LedgerRefusal> {
        let canonical = fs::canonicalize(workspace).map_err(|_| unavailable())?;
        let metadata = fs::metadata(&canonical).map_err(|_| unavailable())?;
        let workspace_id = (metadata.dev(), metadata.ino());
        let cache_ids = cache_identities(policy);
        walk_directory(state_dir, Some(workspace_id), mode, &cache_ids)
    }

    #[cfg(test)]
    pub(crate) fn open_test_directory(path: &Path) -> Result<Self, LedgerRefusal> {
        walk_directory(path, None, OpenMode::Create, &[])?.ok_or_else(unavailable)
    }

    pub(crate) fn open_child(&self, name: &str, flags: i32, mode: u32) -> io::Result<File> {
        let name = CString::new(name).map_err(|_| io::Error::from(ErrorKind::InvalidInput))?;
        openat_file(self.dir.as_raw_fd(), &name, flags | libc::O_CLOEXEC, mode)
    }

    pub(crate) fn mkdir_child(&self, name: &str, mode: u32) -> io::Result<()> {
        let name = CString::new(name).map_err(|_| io::Error::from(ErrorKind::InvalidInput))?;
        // SAFETY: `self.dir` is open, and `name` is NUL-terminated and outlives the call.
        let result =
            unsafe { libc::mkdirat(self.dir.as_raw_fd(), name.as_ptr(), mode as libc::mode_t) };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub(crate) fn open_child_directory(&self, name: &str) -> io::Result<Self> {
        let file = self.open_child(
            name,
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
            0,
        )?;
        Ok(Self { dir: file })
    }

    pub(crate) fn chmod(&self, mode: u32) -> io::Result<()> {
        // SAFETY: `self.dir` is an open descriptor owned by this value.
        let result = unsafe { libc::fchmod(self.dir.as_raw_fd(), mode as libc::mode_t) };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub(crate) fn child_kind(&self, name: &str) -> io::Result<Option<ChildKind>> {
        let name = CString::new(name).map_err(|_| io::Error::from(ErrorKind::InvalidInput))?;
        match fstatat_nofollow(&self.dir, &name) {
            Ok(stat) => Ok(Some(match entry_kind(&stat) {
                EntryKind::Symlink => ChildKind::Other,
                EntryKind::Directory => ChildKind::Directory,
                EntryKind::Other => {
                    let mode = stat.st_mode as u32;
                    if mode & (libc::S_IFMT as u32) == (libc::S_IFREG as u32) {
                        ChildKind::Regular
                    } else {
                        ChildKind::Other
                    }
                }
            })),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn read_child_bytes(
        &self,
        name: &str,
        max_bytes: u64,
    ) -> io::Result<Option<Vec<u8>>> {
        let opened = self.open_child(
            name,
            libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW,
            0,
        );
        let file = match opened {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        if !file.metadata()?.is_file() {
            return Err(io::Error::from(ErrorKind::InvalidInput));
        }
        let mut bytes = Vec::new();
        file.take(max_bytes + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > max_bytes {
            return Err(io::Error::from(ErrorKind::InvalidData));
        }
        Ok(Some(bytes))
    }

    pub(crate) fn rename_child(&self, from: &str, to: &str) -> io::Result<()> {
        let from = CString::new(from).map_err(|_| io::Error::from(ErrorKind::InvalidInput))?;
        let to = CString::new(to).map_err(|_| io::Error::from(ErrorKind::InvalidInput))?;
        // SAFETY: the directory descriptor is owned by `self`, and both names
        // are NUL-terminated and outlive the call.
        let result = unsafe {
            libc::renameat(
                self.dir.as_raw_fd(),
                from.as_ptr(),
                self.dir.as_raw_fd(),
                to.as_ptr(),
            )
        };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub(crate) fn sync(&self) -> io::Result<()> {
        self.dir.sync_all()
    }
}

/// What one entry under a pinned directory is, without following a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChildKind {
    Regular,
    Directory,
    Other,
}

#[cfg(test)]
pub(crate) mod test_hook {
    use std::cell::RefCell;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Boundary {
        DuringWalk,
        BeforeLinkFollow,
        AfterCheck,
        BeforeLock,
        BeforeWrite,
        BeforeRename,
    }

    type Hook = Box<dyn FnMut(Boundary)>;

    thread_local! {
        static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    pub(crate) struct Reset;

    impl Drop for Reset {
        fn drop(&mut self) {
            HOOK.with(|slot| {
                slot.borrow_mut().take();
            });
        }
    }

    pub(crate) fn install(hook: impl FnMut(Boundary) + 'static) -> Reset {
        HOOK.with(|slot| {
            assert!(
                slot.borrow().is_none(),
                "a state-location hook is installed"
            );
            *slot.borrow_mut() = Some(Box::new(hook));
        });
        Reset
    }

    pub(crate) fn fire(boundary: Boundary) {
        HOOK.with(|slot| {
            if let Some(hook) = slot.borrow_mut().as_mut() {
                hook(boundary);
            }
        });
    }
}

#[cfg(test)]
pub(crate) fn fire_boundary(boundary: test_hook::Boundary) {
    test_hook::fire(boundary);
}

#[cfg(test)]
#[path = "state_location_tests.rs"]
mod tests;
