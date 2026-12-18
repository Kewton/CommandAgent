//! User-wide credential store at `~/.commandagent/credentials.env` (Issue #1358).
//!
//! The store is read once at process start and kept in a `OnceLock` snapshot.
//! Unix opens walk from the home directory with `openat`/`fstatat` without
//! following symlinks, check ownership and modes on the opened descriptors, and
//! refuse anything that is not a private regular file. Only paths and reasons
//! are reported; values and key names never appear in a refusal.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

use crate::sensitive_data::{
    CollectionRefusal, MAX_DOTENV_BYTES, RegistrationRefusal, SecretCatalog, parse_dotenv,
};

/// The user-wide store file relative to `$HOME`.
pub(crate) const CREDENTIALS_RELATIVE_PATH: &str = ".commandagent/credentials.env";

/// The state of `~/.commandagent/credentials.env` in this process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreState {
    /// There is no store, or `$HOME` is missing or unusable.
    Absent,
    /// `~/.commandagent` is a symlink or not a directory; the store is not read.
    Ignored(String),
    /// A valid store was read; the values still have to fit the catalog.
    Loaded(Store),
    /// The store exists but was refused.
    Refused(CollectionRefusal),
}

/// A parsed credentials file. `pairs` keeps every line in order, including
/// duplicate keys, so every value is registered; `last` keeps the last value
/// for each name for resolution.
#[derive(Clone, PartialEq, Eq)]
pub struct Store {
    pairs: Vec<(String, String)>,
    last: BTreeMap<String, String>,
}

impl Store {
    fn from_pairs(pairs: Vec<(String, String)>) -> Self {
        let mut last = BTreeMap::new();
        for (name, value) in &pairs {
            last.insert(name.clone(), value.clone());
        }
        Self { pairs, last }
    }

    /// The number of distinct keys in the store.
    pub fn len(&self) -> usize {
        self.last.len()
    }

    pub fn is_empty(&self) -> bool {
        self.last.is_empty()
    }

    /// Every parsed pair in file order, duplicates included.
    pub fn pairs(&self) -> &[(String, String)] {
        &self.pairs
    }

    /// The value of the last line naming `name`.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.last.get(name).map(String::as_str)
    }
}

impl std::fmt::Debug for Store {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Store")
            .field("keys", &self.last.len())
            .finish_non_exhaustive()
    }
}

static SNAPSHOT: OnceLock<StoreState> = OnceLock::new();
static ABSENT: StoreState = StoreState::Absent;

/// Initialize the process snapshot once. Later calls do nothing.
pub fn init_snapshot(home: Option<&Path>) {
    let state = match home {
        Some(home) if home.as_os_str().is_empty() || !home.is_absolute() => StoreState::Absent,
        Some(home) => load_from_home(home),
        None => StoreState::Absent,
    };
    let _ = SNAPSHOT.set(state);
}

/// Initialize the process snapshot from `$HOME`.
pub fn init_snapshot_from_process_home() {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    init_snapshot(home.as_deref());
}

/// The process snapshot. An uninitialized process sees `Absent` and never
/// touches the disk.
pub fn snapshot() -> &'static StoreState {
    SNAPSHOT.get().unwrap_or(&ABSENT)
}

/// The loaded store of the process snapshot, if there is one.
pub(crate) fn snapshot_store() -> Option<&'static Store> {
    match snapshot() {
        StoreState::Loaded(store) => Some(store),
        StoreState::Absent | StoreState::Ignored(_) | StoreState::Refused(_) => None,
    }
}

/// Resolve `name` from the process snapshot's loaded store.
pub(crate) fn snapshot_resolve(name: &str) -> Option<&'static str> {
    resolve(snapshot_store()?, name)
}

/// Resolve a name from a loaded store. An empty or whitespace-only value is
/// treated as unset.
pub fn resolve<'a>(store: &'a Store, name: &str) -> Option<&'a str> {
    store.get(name).filter(|value| !value.trim().is_empty())
}

/// Register every non-empty value in `store` as a credential. The catalog
/// already holds the values that must claim their slots first (held values and
/// built-in or compatible process keys). Any refusal fails the whole store.
pub fn register_store(catalog: &mut SecretCatalog, store: &Store) -> Result<(), CollectionRefusal> {
    for (name, value) in store.pairs() {
        if value.trim().is_empty() {
            continue;
        }
        if let Err(refusal) = catalog.register_credential(name, value) {
            return Err(collection_refusal(name, refusal));
        }
    }
    Ok(())
}

pub(crate) fn collection_refusal(name: &str, refusal: RegistrationRefusal) -> CollectionRefusal {
    match refusal {
        RegistrationRefusal::TooShort { .. } => CollectionRefusal::CredentialTooShort {
            name: name.to_string(),
            limit: crate::sensitive_data::MIN_GENERIC_SECRET_LEN,
        },
        RegistrationRefusal::Reserved { .. } => CollectionRefusal::ReservedValue {
            name: name.to_string(),
        },
        RegistrationRefusal::CatalogFull { limit } => CollectionRefusal::TooManyValues { limit },
    }
}

/// Read `home/.commandagent/credentials.env` without caching. `home` must be
/// an absolute path; an empty or relative one resolves to `Absent`.
pub fn load_from_home(home: &Path) -> StoreState {
    if home.as_os_str().is_empty() || !home.is_absolute() {
        return StoreState::Absent;
    }
    #[cfg(unix)]
    {
        load_from_home_unix(home)
    }
    #[cfg(not(unix))]
    {
        if home.join(CREDENTIALS_RELATIVE_PATH).exists() {
            StoreState::Refused(CollectionRefusal::Read {
                path: home.join(CREDENTIALS_RELATIVE_PATH).display().to_string(),
                message: "credentials store is not supported on this platform".to_string(),
            })
        } else {
            StoreState::Absent
        }
    }
}

#[cfg(unix)]
fn load_from_home_unix(home: &Path) -> StoreState {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;

    let dir_display = home.join(".commandagent").display().to_string();
    let file_display = home.join(CREDENTIALS_RELATIVE_PATH).display().to_string();
    let refusal = |path: String, message: String| {
        StoreState::Refused(CollectionRefusal::Read { path, message })
    };
    let cstring = |value: &Path| CString::new(value.as_os_str().as_bytes()).ok();

    let Some(home_path) = cstring(home) else {
        return refusal(
            home.display().to_string(),
            "path contains a NUL byte".to_string(),
        );
    };
    let Some(commandagent_name) = CString::new(".commandagent").ok() else {
        return refusal(dir_display, "path contains a NUL byte".to_string());
    };
    let Some(file_name) = CString::new("credentials.env").ok() else {
        return refusal(file_display, "path contains a NUL byte".to_string());
    };

    // 1. Open the home directory.
    // SAFETY: `home_path` is a valid NUL-terminated path, and `open` takes no other pointers.
    let home_fd = unsafe {
        libc::open(
            home_path.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if home_fd < 0 {
        let error = std::io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::ENOENT) | Some(libc::ENOTDIR) => StoreState::Absent,
            _ => refusal(home.display().to_string(), error.to_string()),
        };
    }
    // SAFETY: `home_fd` was just returned by `open` and is owned here once.
    let home_fd = unsafe { OwnedFd::from_raw_fd(home_fd) };

    // 2. Classify `.commandagent` without following symlinks.
    // SAFETY: an all-zero `stat` is a valid plain-data value.
    let mut dir_stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `home_fd` is open, `commandagent_name` is NUL-terminated, and `dir_stat` is writable.
    let result = unsafe {
        libc::fstatat(
            home_fd.as_raw_fd(),
            commandagent_name.as_ptr(),
            &raw mut dir_stat,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if result != 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENOENT) {
            return StoreState::Absent;
        }
        return refusal(dir_display, error.to_string());
    }
    let dir_type = dir_stat.st_mode & libc::S_IFMT;
    if dir_type == libc::S_IFLNK {
        return StoreState::Ignored("~/.commandagent is a symlink".to_string());
    }
    if dir_type != libc::S_IFDIR {
        return StoreState::Ignored("~/.commandagent is not a directory".to_string());
    }

    // 3. Open `.commandagent` without following a link.
    // SAFETY: `home_fd` is open and `commandagent_name` is a valid NUL-terminated path.
    let dir_fd = unsafe {
        libc::openat(
            home_fd.as_raw_fd(),
            commandagent_name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if dir_fd < 0 {
        let error = std::io::Error::last_os_error();
        return refusal(dir_display, error.to_string());
    }
    // SAFETY: `dir_fd` was just returned by `openat` and is owned here once.
    let dir_fd = unsafe { OwnedFd::from_raw_fd(dir_fd) };

    // 4. Inspect `credentials.env` without following symlinks.
    // SAFETY: an all-zero `stat` is a valid plain-data value.
    let mut file_stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `dir_fd` is open, `file_name` is NUL-terminated, and `file_stat` is writable.
    let result = unsafe {
        libc::fstatat(
            dir_fd.as_raw_fd(),
            file_name.as_ptr(),
            &raw mut file_stat,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if result != 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENOENT) {
            return StoreState::Absent;
        }
        return refusal(file_display, error.to_string());
    }
    let file_type = file_stat.st_mode & libc::S_IFMT;
    if file_type == libc::S_IFLNK {
        return refusal(file_display, "credentials.env is a symlink".to_string());
    }
    if file_type != libc::S_IFREG {
        return refusal(
            file_display,
            "credentials.env is not a regular file".to_string(),
        );
    }

    // 5. Open the file without following a link and without blocking.
    // SAFETY: `dir_fd` is open and `file_name` is a valid NUL-terminated path.
    let file_fd = unsafe {
        libc::openat(
            dir_fd.as_raw_fd(),
            file_name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if file_fd < 0 {
        let error = std::io::Error::last_os_error();
        return refusal(file_display, error.to_string());
    }
    // SAFETY: `file_fd` was just returned by `openat` and is owned here once.
    let file_fd = unsafe { OwnedFd::from_raw_fd(file_fd) };

    // 6. Check the opened descriptors.
    // SAFETY: `geteuid` takes no pointers and cannot fail.
    let euid = unsafe { libc::geteuid() };
    // SAFETY: an all-zero `stat` is a valid plain-data value.
    let mut opened_dir: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `dir_fd` is open and `opened_dir` is writable.
    if unsafe { libc::fstat(dir_fd.as_raw_fd(), &raw mut opened_dir) } != 0 {
        let error = std::io::Error::last_os_error();
        return refusal(dir_display, error.to_string());
    }
    if opened_dir.st_mode & libc::S_IFMT != libc::S_IFDIR {
        return refusal(
            dir_display,
            "~/.commandagent is not a directory".to_string(),
        );
    }
    if opened_dir.st_uid != euid {
        return refusal(
            dir_display,
            "~/.commandagent is not owned by the current user".to_string(),
        );
    }
    if opened_dir.st_mode & 0o022 != 0 {
        return refusal(
            dir_display,
            "~/.commandagent is writable by group or others".to_string(),
        );
    }
    // SAFETY: an all-zero `stat` is a valid plain-data value.
    let mut opened_file: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `file_fd` is open and `opened_file` is writable.
    if unsafe { libc::fstat(file_fd.as_raw_fd(), &raw mut opened_file) } != 0 {
        let error = std::io::Error::last_os_error();
        return refusal(file_display, error.to_string());
    }
    if opened_file.st_mode & libc::S_IFMT != libc::S_IFREG {
        return refusal(
            file_display,
            "credentials.env is not a regular file".to_string(),
        );
    }
    if opened_file.st_uid != euid {
        return refusal(
            file_display,
            "credentials.env is not owned by the current user".to_string(),
        );
    }
    if opened_file.st_mode & 0o077 != 0 {
        return refusal(
            file_display,
            "credentials.env is accessible by group or others; use mode 0600".to_string(),
        );
    }
    if opened_file.st_nlink != 1 {
        return refusal(
            file_display,
            "credentials.env has more than one hard link".to_string(),
        );
    }

    // 7. Read the bounded content from the same descriptor.
    let mut bytes = Vec::with_capacity(MAX_DOTENV_BYTES + 1);
    let mut buffer = [0u8; 8192];
    while bytes.len() <= MAX_DOTENV_BYTES {
        let room = MAX_DOTENV_BYTES + 1 - bytes.len();
        let want = room.min(buffer.len());
        // SAFETY: `file_fd` is open and `buffer` is writable for `want` bytes.
        let count = unsafe { libc::read(file_fd.as_raw_fd(), buffer.as_mut_ptr().cast(), want) };
        match count {
            count if count > 0 => bytes.extend_from_slice(&buffer[..count as usize]),
            0 => break,
            _ if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted => {}
            _ => {
                let error = std::io::Error::last_os_error();
                return refusal(file_display, error.to_string());
            }
        }
    }
    if bytes.len() > MAX_DOTENV_BYTES {
        return StoreState::Refused(CollectionRefusal::FileTooLarge {
            path: file_display,
            limit: MAX_DOTENV_BYTES,
        });
    }
    let content = match String::from_utf8(bytes) {
        Ok(content) => content,
        Err(_) => {
            return refusal(
                file_display,
                "credentials.env is not valid UTF-8".to_string(),
            );
        }
    };
    StoreState::Loaded(Store::from_pairs(parse_dotenv(&content)))
}
