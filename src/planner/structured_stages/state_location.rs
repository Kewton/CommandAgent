//! G4's state directory location check and its pinned directory handle (Issue #989).
//!
//! The shared check in [`super::ledger`] judges the final destination of a state
//! directory after resolving links. G4 additionally refuses a destination whose
//! resolution walks through a directory entry inside the workspace: commands of
//! the run can replace that entry, so a link that leads outside now can lead to
//! another empty directory later and hide a saved secret's mark. The final
//! directory is pinned on an open descriptor, and the ledger's lock, reads,
//! writes, renames, and directory syncs go through that descriptor rather than a
//! path walked again.
//!
//! This module is a leaf: [`super::ledger`] keeps the shared check and calls the
//! G4-only check and handle from here. G5 has its own ledger and is not touched.

use std::collections::VecDeque;
use std::ffi::{CString, OsString};
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

use super::ledger::LedgerRefusal;

/// More link expansions than any sane path needs; a cycle or a chain past this
/// is an unresolved location, never a safe one.
const MAX_SYMLINK_JUMPS: usize = 40;

fn unavailable() -> LedgerRefusal {
    LedgerRefusal::Unavailable
}

/// The G4-only check for a state directory before any provider call or ledger
/// open. It keeps the shared final-destination and writable-cache refusals and
/// adds the refusal of any resolution that walks through an entry inside the
/// workspace, including relative targets and targets with `.` or `..`.
pub(crate) fn check_g4_state_dir(state_dir: &Path, workspace: &Path) -> Result<(), LedgerRefusal> {
    checked_g4_state_location(state_dir, workspace).map(|_| ())
}

/// The same check, returning the resolved destination so the caller can pin
/// exactly the directory it checked instead of resolving the spelling again.
pub(crate) fn checked_g4_state_location(
    state_dir: &Path,
    workspace: &Path,
) -> Result<PathBuf, LedgerRefusal> {
    super::ledger::refuse_state_dir_inside_workspace(state_dir, workspace)?;
    let resolved = resolve_state_location(state_dir, Some(workspace))?;
    #[cfg(test)]
    test_hook::fire(test_hook::Boundary::AfterCheck);
    Ok(resolved)
}

/// Resolve a store directory supplied directly (the ledger's own unit tests).
/// It follows outside links and refuses dangling links, cycles, non-directories,
/// and a missing tail that could still lead anywhere, but it has no workspace
/// to refuse entries inside of. Production callers use
/// [`checked_g4_state_location`] first.
#[cfg(test)]
pub(crate) fn resolve_store_path(path: &Path) -> Result<PathBuf, LedgerRefusal> {
    resolve_state_location(path, None)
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

fn path_of(components: &[OsString]) -> PathBuf {
    let mut path = PathBuf::from("/");
    for component in components {
        path.push(component);
    }
    path
}

fn file_id(metadata: &fs::Metadata) -> (u64, u64) {
    (metadata.dev(), metadata.ino())
}

struct Resolver {
    workspace_id: Option<(u64, u64)>,
    root_id: (u64, u64),
    resolved: Vec<OsString>,
    identities: Vec<(u64, u64)>,
    current_id: (u64, u64),
    pending: VecDeque<Step>,
    jumps: usize,
}

impl Resolver {
    fn reset_to_root(&mut self) {
        self.resolved.clear();
        self.identities.clear();
        self.identities.push(self.root_id);
        self.current_id = self.root_id;
    }

    fn inside_workspace_root(&self) -> bool {
        self.workspace_id == Some(self.current_id)
    }

    fn mark_pending(&self) -> bool {
        self.pending.iter().any(|step| matches!(step, Step::Marker))
    }
}

fn resolve_state_location(path: &Path, workspace: Option<&Path>) -> Result<PathBuf, LedgerRefusal> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|_| unavailable())?
            .join(path)
    };
    let root = fs::metadata("/").map_err(|_| unavailable())?;
    let root_id = file_id(&root);
    let (workspace_id, workspace_components) = match workspace {
        Some(workspace) => {
            let canonical = fs::canonicalize(workspace).map_err(|_| unavailable())?;
            let metadata = fs::metadata(&canonical).map_err(|_| unavailable())?;
            let components = canonical
                .components()
                .filter_map(|component| match component {
                    Component::Normal(name) => Some(name.to_os_string()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            (Some(file_id(&metadata)), components)
        }
        None => (None, Vec::new()),
    };

    let mut resolver = Resolver {
        workspace_id,
        root_id,
        resolved: Vec::new(),
        identities: vec![root_id],
        current_id: root_id,
        pending: VecDeque::from(steps_of(&absolute)),
        jumps: 0,
    };
    resolver.reset_to_root();

    while let Some(step) = resolver.pending.pop_front() {
        match step {
            Step::Cur | Step::Marker => {}
            Step::Parent => {
                if resolver.identities.len() > 1 {
                    resolver.identities.pop();
                    resolver.resolved.pop();
                    resolver.current_id = *resolver.identities.last().unwrap_or(&root_id);
                }
            }
            Step::Name(name) => {
                if resolver.inside_workspace_root() {
                    return Err(LedgerRefusal::StateDirInsideWorkspace);
                }
                let candidate = path_of(&resolver.resolved).join(&name);
                let metadata = match fs::symlink_metadata(&candidate) {
                    Ok(metadata) => metadata,
                    Err(error) if error.kind() == ErrorKind::NotFound => {
                        if resolver.mark_pending() {
                            return Err(unavailable());
                        }
                        let mut tail = vec![name];
                        for remaining in resolver.pending.drain(..) {
                            match remaining {
                                Step::Cur => {}
                                Step::Parent | Step::Marker => return Err(unavailable()),
                                Step::Name(name) => tail.push(name),
                            }
                        }
                        resolver.resolved.extend(tail);
                        let resolved = path_of(&resolver.resolved);
                        if !workspace_components.is_empty()
                            && resolved
                                .components()
                                .filter_map(|component| match component {
                                    Component::Normal(name) => Some(name.to_os_string()),
                                    _ => None,
                                })
                                .collect::<Vec<_>>()
                                .starts_with(&workspace_components)
                        {
                            return Err(LedgerRefusal::StateDirInsideWorkspace);
                        }
                        return Ok(resolved);
                    }
                    Err(_) => return Err(unavailable()),
                };
                if metadata.file_type().is_symlink() {
                    resolver.jumps += 1;
                    if resolver.jumps > MAX_SYMLINK_JUMPS {
                        return Err(unavailable());
                    }
                    let target = fs::read_link(&candidate).map_err(|_| unavailable())?;
                    if target.as_os_str().is_empty() {
                        return Err(unavailable());
                    }
                    if target.is_absolute() {
                        resolver.reset_to_root();
                    }
                    let target_steps = steps_of(&target);
                    resolver.pending.push_front(Step::Marker);
                    for step in target_steps.into_iter().rev() {
                        resolver.pending.push_front(step);
                    }
                    continue;
                }
                if !metadata.is_dir() {
                    return Err(unavailable());
                }
                let id = file_id(&metadata);
                resolver.resolved.push(name);
                resolver.identities.push(id);
                resolver.current_id = id;
            }
        }
    }

    if resolver.inside_workspace_root() {
        return Err(LedgerRefusal::StateDirInsideWorkspace);
    }
    if !workspace_components.is_empty() && resolver.resolved.starts_with(&workspace_components) {
        return Err(LedgerRefusal::StateDirInsideWorkspace);
    }
    Ok(path_of(&resolver.resolved))
}

/// A directory opened once without following links, then used through its
/// descriptor for every lock and ledger operation.
#[derive(Debug)]
pub(crate) struct PinnedDirectory {
    dir: File,
    path: PathBuf,
}

impl PinnedDirectory {
    /// Open `resolved` from `/` without following any link, creating missing
    /// directories owner-only. A link or non-directory in the place of a
    /// checked component is an explicit failure, never followed.
    pub(crate) fn open_or_create(resolved: &Path) -> Result<Self, LedgerRefusal> {
        if !resolved.is_absolute() {
            return Err(unavailable());
        }
        let mut current = File::open("/").map_err(|_| unavailable())?;
        for component in resolved.components() {
            match component {
                Component::RootDir | Component::CurDir => {}
                Component::Normal(name) => {
                    current = open_or_create_dir(&current, name)?;
                }
                Component::ParentDir | Component::Prefix(_) => return Err(unavailable()),
            }
        }
        Ok(Self {
            dir: current,
            path: resolved.to_path_buf(),
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn open_child(&self, name: &str, flags: i32, mode: u32) -> io::Result<File> {
        let name = CString::new(name).map_err(|_| io::Error::from(ErrorKind::InvalidInput))?;
        openat_file(self.dir.as_raw_fd(), &name, flags | libc::O_CLOEXEC, mode)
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

    /// Check that the path still names the directory this handle holds. The
    /// ledger's own I/O never relies on this: only the argument archive beside
    /// it is written by path, because its writer is outside this issue's scope.
    pub(crate) fn verify_path(&self) -> io::Result<()> {
        let path_metadata = fs::symlink_metadata(&self.path)?;
        if !path_metadata.is_dir() {
            return Err(io::Error::from(ErrorKind::InvalidInput));
        }
        let held = self.dir.metadata()?;
        if file_id(&path_metadata) != file_id(&held) {
            return Err(io::Error::from(ErrorKind::InvalidInput));
        }
        Ok(())
    }
}

fn open_or_create_dir(parent: &File, name: &std::ffi::OsStr) -> Result<File, LedgerRefusal> {
    let name = CString::new(name.as_bytes()).map_err(|_| unavailable())?;
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    match openat_file(parent.as_raw_fd(), &name, flags, 0) {
        Ok(file) => Ok(file),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            // SAFETY: the parent descriptor is open, and `name` is NUL-terminated.
            let created = unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) };
            if created != 0 {
                let error = io::Error::last_os_error();
                if error.kind() != ErrorKind::AlreadyExists {
                    return Err(unavailable());
                }
            }
            openat_file(parent.as_raw_fd(), &name, flags, 0).map_err(|_| unavailable())
        }
        Err(_) => Err(unavailable()),
    }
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

#[cfg(test)]
pub(crate) mod test_hook {
    use std::cell::RefCell;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Boundary {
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
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};

    use super::{
        MAX_SYMLINK_JUMPS, PinnedDirectory, checked_g4_state_location, resolve_state_location,
        test_hook, test_hook::Boundary,
    };
    use crate::planner::structured_stages::ledger::LedgerRefusal;

    struct Base {
        _root: tempfile::TempDir,
        root: PathBuf,
        workspace: PathBuf,
    }

    impl Base {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let root = fs::canonicalize(temp.path()).unwrap();
            let workspace = root.join("workspace");
            fs::create_dir_all(&workspace).unwrap();
            Self {
                _root: temp,
                root,
                workspace,
            }
        }

        fn path(&self) -> &Path {
            &self.root
        }
    }

    #[test]
    fn a_workspace_link_is_refused_at_the_first_step_and_in_a_two_step_chain() {
        let base = Base::new();
        let safe = base.path().join("safe");
        fs::create_dir_all(&safe).unwrap();
        let one_step = base.workspace.join(".state");
        symlink(&safe, &one_step).unwrap();
        assert_eq!(
            checked_g4_state_location(&one_step, &base.workspace),
            Err(LedgerRefusal::StateDirInsideWorkspace)
        );
        assert_eq!(
            checked_g4_state_location(&one_step.join("below"), &base.workspace),
            Err(LedgerRefusal::StateDirInsideWorkspace)
        );

        let m = base.workspace.join("m");
        symlink(&safe, &m).unwrap();
        let outer = base.path().join("outer");
        symlink(base.workspace.join("m").join("."), &outer).unwrap();
        assert_eq!(
            checked_g4_state_location(&outer, &base.workspace),
            Err(LedgerRefusal::StateDirInsideWorkspace)
        );
        assert_eq!(
            checked_g4_state_location(&outer.join("below"), &base.workspace),
            Err(LedgerRefusal::StateDirInsideWorkspace)
        );
    }

    #[test]
    fn a_relative_link_through_the_workspace_is_refused_too() {
        let base = Base::new();
        let safe = base.path().join("safe");
        fs::create_dir_all(&safe).unwrap();
        symlink("../safe", base.workspace.join("m")).unwrap();
        let outer = base.path().join("outer");
        symlink("workspace/m/.", &outer).unwrap();
        assert_eq!(
            checked_g4_state_location(&outer, &base.workspace),
            Err(LedgerRefusal::StateDirInsideWorkspace)
        );
    }

    #[test]
    fn an_outside_link_is_a_positive_control() {
        let base = Base::new();
        let safe = base.path().join("safe");
        fs::create_dir_all(&safe).unwrap();
        let outside = base.path().join("outside-link");
        symlink("safe", &outside).unwrap();
        assert_eq!(
            checked_g4_state_location(&outside, &base.workspace),
            Ok(safe.clone())
        );
        assert_eq!(
            checked_g4_state_location(&outside.join("new"), &base.workspace),
            Ok(safe.join("new"))
        );
    }

    #[test]
    fn a_missing_tail_under_an_outside_directory_is_allowed_and_under_the_workspace_is_refused() {
        let base = Base::new();
        let outside = base.path().join("state");
        assert_eq!(
            checked_g4_state_location(&outside.join("a/b"), &base.workspace),
            Ok(outside.join("a/b"))
        );
        assert_eq!(
            checked_g4_state_location(&base.workspace.join("a/b"), &base.workspace),
            Err(LedgerRefusal::StateDirInsideWorkspace)
        );
        assert_eq!(
            checked_g4_state_location(&base.path().join("not-made/../state"), &base.workspace),
            Err(LedgerRefusal::Unavailable)
        );
    }

    #[test]
    fn dangling_links_cycles_and_too_many_jumps_are_never_safe() {
        let base = Base::new();
        let dangling = base.path().join("dangling");
        symlink(base.path().join("missing"), &dangling).unwrap();
        assert_eq!(
            checked_g4_state_location(&dangling, &base.workspace),
            Err(LedgerRefusal::Unavailable)
        );

        let one = base.path().join("one");
        let two = base.path().join("two");
        symlink(&two, &one).unwrap();
        symlink(&one, &two).unwrap();
        assert_eq!(
            resolve_state_location(&one, None),
            Err(LedgerRefusal::Unavailable)
        );

        let mut previous = base.path().join("safe");
        fs::create_dir_all(&previous).unwrap();
        for index in 0..=MAX_SYMLINK_JUMPS {
            let next = base.path().join(format!("chain-{index}"));
            symlink(&previous, &next).unwrap();
            previous = next;
        }
        assert_eq!(
            resolve_state_location(&previous, None),
            Err(LedgerRefusal::Unavailable)
        );
    }

    #[test]
    fn a_workspace_spelled_with_another_case_is_still_the_workspace_on_a_folding_volume() {
        let base = Base::new();
        let safe = base.path().join("safe");
        fs::create_dir_all(&safe).unwrap();
        let alias = base.path().join("WORKSPACE");
        if !alias.exists() {
            return;
        }
        symlink(&safe, base.workspace.join("link")).unwrap();
        let through_alias = alias.join("link");
        assert_eq!(
            checked_g4_state_location(&through_alias, &base.workspace),
            Err(LedgerRefusal::StateDirInsideWorkspace)
        );
    }

    #[test]
    fn a_pinned_directory_keeps_its_handle_when_the_checked_path_is_swapped() {
        let base = Base::new();
        let safe = base.path().join("safe");
        let elsewhere = base.path().join("elsewhere");
        fs::create_dir_all(&safe).unwrap();
        fs::create_dir_all(&elsewhere).unwrap();
        let link = base.path().join("state-link");
        symlink(&safe, &link).unwrap();
        let resolved = checked_g4_state_location(&link, &base.workspace).unwrap();
        let pin = PinnedDirectory::open_or_create(&resolved).unwrap();
        assert_eq!(pin.path(), resolved);
        assert!(pin.verify_path().is_ok());

        fs::remove_file(&link).unwrap();
        symlink(&elsewhere, &link).unwrap();
        assert_eq!(pin.path(), resolved);
        assert!(pin.path().starts_with(&safe));
        assert!(pin.sync().is_ok());

        fs::remove_dir(&safe).unwrap();
        symlink(&elsewhere, &safe).unwrap();
        assert!(pin.verify_path().is_err());
    }

    #[test]
    fn the_after_check_boundary_can_swap_a_link_without_redirecting_the_pin() {
        let base = Base::new();
        let safe = base.path().join("safe");
        let elsewhere = base.path().join("elsewhere");
        fs::create_dir_all(&safe).unwrap();
        fs::create_dir_all(&elsewhere).unwrap();
        let link = base.path().join("state-link");
        symlink(&safe, &link).unwrap();
        let hook_link = link.clone();
        let hook_elsewhere = elsewhere.clone();
        let _hook = test_hook::install(move |boundary| {
            if boundary == Boundary::AfterCheck {
                fs::remove_file(&hook_link).unwrap();
                symlink(&hook_elsewhere, &hook_link).unwrap();
            }
        });
        let resolved = checked_g4_state_location(&link, &base.workspace).unwrap();
        let pin = PinnedDirectory::open_or_create(&resolved).unwrap();
        assert!(pin.path().starts_with(&safe));
        assert!(fs::read_dir(&elsewhere).unwrap().next().is_none());
    }
}
