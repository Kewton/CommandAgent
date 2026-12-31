//! Session-scoped spill files for truncated tool output (Issue #1416).
//!
//! Bash streams that exceed the stream cap keep their full text under
//! `<root>/s/<safe-session>-<8 hex>/bash/`, and Kev blobs share the same
//! session directory under `kev/`. The root is `/tmp/commandagent-<euid>/` or
//! `KEV_BLOB_DIR` when set. Every directory is opened fd-relative with
//! `O_NOFOLLOW | O_DIRECTORY` and verified as a private directory owned by the
//! current user before anything is written.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use super::spill_history::SpillDelivery;

#[cfg(unix)]
use unix_impl::ActiveDirs;

pub const FILE_LIMIT_BYTES: usize = 4 * 1024 * 1024;
pub const FILE_HEAD_BYTES: usize = 2 * 1024 * 1024;
pub const SESSION_TOTAL_LIMIT_BYTES: u64 = 64 * 1024 * 1024;
pub const SESSION_FILE_LIMIT: usize = 256;
/// Small history-layer saves stop at 192 files so the remaining 64 stay
/// available for over-24,000-byte streams and Kev blobs.
pub const HISTORY_FILE_LIMIT: usize = 192;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamKind {
    Stdout,
    Stderr,
}

impl StreamKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpillSkipReason {
    UnsafeDir,
    SpillLimit,
    IoError,
    UnsupportedPlatform,
    CleanupUnsafe,
}

impl SpillSkipReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UnsafeDir => "unsafe_dir",
            Self::SpillLimit => "spill_limit",
            Self::IoError => "io_error",
            Self::UnsupportedPlatform => "unsupported_platform",
            Self::CleanupUnsafe => "cleanup_unsafe",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedSpill {
    pub path: PathBuf,
    pub file_truncated: bool,
    pub original_bytes: usize,
    pub original_lines: usize,
    pub saved_head_lines: usize,
    pub spill_index: u64,
    pub dropped_bytes: u64,
    pub captured_total_bytes: u64,
    pub original_head_lines: Option<usize>,
}

pub fn dropped_stream_marker(heading: &str, dropped_bytes: u64) -> String {
    format!(
        "[commandagent: {heading}: the middle was omitted; capture dropped {dropped_bytes} bytes]"
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpillSave {
    Saved(SavedSpill),
    Skipped(SpillSkipReason),
}

/// Quotes a spill path for shell guidance unless it already uses only
/// `[A-Za-z0-9._/-]`.
pub fn quote_spill_path(path: &str) -> String {
    if path
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'/' | b'-'))
    {
        path.to_string()
    } else {
        format!("'{}'", path.replace('\'', "'\\''"))
    }
}

pub fn saved_guidance(path: &Path, first_omitted_line: usize, last_omitted_line: usize) -> String {
    saved_guidance_for_stream(path, first_omitted_line, last_omitted_line, 0)
}

fn saved_guidance_text(
    quoted: &str,
    dropped_bytes: u64,
    full_read: String,
    dropped_read: String,
) -> String {
    if dropped_bytes > 0 {
        format!("truncated output saved to {quoted}; {dropped_read}")
    } else {
        format!("full output saved to {quoted}; {full_read}")
    }
}

pub fn saved_guidance_for_stream(
    path: &Path,
    first_omitted_line: usize,
    last_omitted_line: usize,
    dropped_bytes: u64,
) -> String {
    let quoted = quote_spill_path(&path.to_string_lossy());
    let first = first_omitted_line.max(1);
    let end = (first + 199).min(last_omitted_line.max(first));
    let full_read = format!(
        "read the omitted lines with sed -n '{first},{end}p' {quoted} or grep -n PATTERN {quoted} (at most 200 lines per call)"
    );
    let dropped_read = format!("use grep -n PATTERN {quoted}");
    saved_guidance_text(&quoted, dropped_bytes, full_read, dropped_read)
}

pub fn truncated_file_guidance(path: &Path, original_bytes: usize, head_lines: usize) -> String {
    truncated_file_guidance_for_stream(path, Some(original_bytes as u64), Some(head_lines), 0)
}

pub fn truncated_file_guidance_for_stream(
    path: &Path,
    original_bytes: Option<u64>,
    head_lines: Option<usize>,
    dropped_bytes: u64,
) -> String {
    let quoted = quote_spill_path(&path.to_string_lossy());
    if dropped_bytes > 0 {
        let bytes_phrase = original_bytes
            .map(|bytes| format!(" of {bytes} bytes"))
            .unwrap_or_default();
        let note = match head_lines {
            Some(lines) if lines > 0 => format!(
                "; original lines 1-{lines} keep their numbers, the gap is marked in the file"
            ),
            _ => "; the gap is marked in the file".to_string(),
        };
        format!(
            "truncated output (first 2 MiB and last 2 MiB{bytes_phrase}) saved to {quoted}{note}; use grep -n PATTERN {quoted}"
        )
    } else {
        let bytes = original_bytes.unwrap_or(0);
        let lines = head_lines.unwrap_or(0);
        let note = if lines > 0 {
            format!("; original lines 1-{lines} keep their numbers, the gap is marked in the file")
        } else {
            "; the gap is marked in the file".to_string()
        };
        format!(
            "truncated output (first 2 MiB and last 2 MiB of {bytes} bytes) saved to {quoted}{note}; use grep -n PATTERN {quoted}"
        )
    }
}

pub fn byte_saved_guidance(path: &Path, start_byte: usize, len_bytes: usize) -> String {
    byte_saved_guidance_for_stream(path, start_byte, len_bytes, 0)
}

pub fn byte_saved_guidance_for_stream(
    path: &Path,
    start_byte: usize,
    len_bytes: usize,
    dropped_bytes: u64,
) -> String {
    let quoted = quote_spill_path(&path.to_string_lossy());
    let full_read = format!(
        "read the omitted bytes with tail -c +{start_byte} {quoted} | head -c {len_bytes} or grep -n -o PATTERN {quoted}"
    );
    let dropped_read = format!("use grep -n -o PATTERN {quoted}");
    saved_guidance_text(&quoted, dropped_bytes, full_read, dropped_read)
}

pub fn not_saved_guidance(reason: SpillSkipReason) -> String {
    not_saved_guidance_for_stream(reason, 0)
}

pub fn not_saved_guidance_for_stream(reason: SpillSkipReason, dropped_bytes: u64) -> String {
    if dropped_bytes > 0 {
        format!("truncated output not saved: {}", reason.as_str())
    } else {
        format!("full output not saved: {}", reason.as_str())
    }
}

/// The default spill root: `/tmp/commandagent-<euid>/`.
pub fn default_root() -> PathBuf {
    #[cfg(unix)]
    let euid = {
        // SAFETY: geteuid takes no arguments and has no preconditions.
        unsafe { libc::geteuid() }
    };
    #[cfg(not(unix))]
    let euid = 0;
    PathBuf::from(format!("/tmp/commandagent-{euid}"))
}

/// Stands for "save nothing": a place below a character device, which no
/// folder can be created at and which holds no file of the run.
const UNUSABLE_ROOT: &str = "/dev/null/commandagent-no-spill-root";

/// The root used by both the spill store and the Kev blob fallback. It is
/// absolute, so the record protection and the store name the same folder.
pub fn spill_root_from_env() -> PathBuf {
    let root = std::env::var("KEV_BLOB_DIR")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(default_root);
    if root.is_absolute() {
        return root;
    }
    absolute_root(&root).unwrap_or_else(|| PathBuf::from(UNUSABLE_ROOT))
}

/// Where the OS takes the relative `root`: from the process folder, never
/// from `--cwd`. `None` when that cannot be told.
///
/// The protection removes `..` from the text, while the OS applies it after
/// following links. So the part up to the last `..` is resolved here. The rest
/// stays as written, so the store still refuses a link or a `.` at the end.
fn absolute_root(root: &Path) -> Option<PathBuf> {
    let current = std::env::current_dir().ok()?;
    let parts: Vec<&str> = root.to_str()?.split('/').collect();
    let Some(last_parent) = parts.iter().rposition(|part| *part == "..") else {
        return Some(current.join(root));
    };
    let rest = parts[last_parent + 1..].join("/");
    // The store refuses a root that ends in `.` or `..`.
    let end = rest.trim_end_matches('/').rsplit('/').next();
    if matches!(end, Some("" | ".")) {
        return None;
    }
    let prefix = current.join(parts[..=last_parent].join("/"));
    let resolved = prefix.canonicalize().ok()?;
    Some(resolved.join(rest.trim_start_matches('/')))
}

/// A shared handle stored in the tool registry and the Kev gate.
#[derive(Debug, Clone)]
pub struct SpillHandle {
    store: SpillStore,
}

impl SpillHandle {
    pub fn store(&self) -> &SpillStore {
        &self.store
    }
}

#[derive(Clone)]
pub struct SpillStore {
    inner: Arc<SpillInner>,
}

impl std::fmt::Debug for SpillStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SpillStore")
            .field("session_id", &self.inner.session_id)
            .field("keep_spill", &self.inner.keep_spill)
            .finish()
    }
}

struct SpillInner {
    state: std::sync::Mutex<StoreState>,
    limits: std::sync::Mutex<Limits>,
    history_delivery: std::sync::Mutex<Option<SpillDelivery>>,
    session_id: String,
    keep_spill: bool,
    eval_events_path: Option<PathBuf>,
    reinspect_count: std::sync::atomic::AtomicU64,
}

#[derive(Default)]
struct Limits {
    total_bytes: u64,
    file_count: usize,
    history_file_count: usize,
    exhausted: bool,
    bash_next_index: u64,
}

enum StoreState {
    #[cfg(unix)]
    Active(Box<ActiveDirs>),
    Unavailable(SpillSkipReason),
}

impl SpillStore {
    /// The run entry: reads `KEV_BLOB_DIR` from the environment only through
    /// [`spill_root_from_env`] and takes `keep_spill` from the caller.
    pub fn open(session_id: &str, keep_spill: bool, config: &crate::config::Config) -> Self {
        Self::with_root(
            &spill_root_from_env(),
            session_id,
            keep_spill,
            SystemTime::now(),
            config.eval_events_path.clone(),
        )
    }

    /// Creates the store for `root`. Tests pass a temporary root, the same
    /// `now` they used for stale-directory mtimes, and an explicit
    /// `eval_events_path`.
    pub fn with_root(
        root: &Path,
        session_id: &str,
        keep_spill: bool,
        now: SystemTime,
        eval_events_path: Option<PathBuf>,
    ) -> Self {
        let session_name = format!("{}-{}", safe_session_component(session_id), random_suffix());
        Self::build(
            root,
            session_id,
            &session_name,
            keep_spill,
            now,
            eval_events_path,
        )
    }

    fn build(
        root: &Path,
        session_id: &str,
        session_name: &str,
        keep_spill: bool,
        now: SystemTime,
        eval_events_path: Option<PathBuf>,
    ) -> Self {
        #[cfg(unix)]
        let state = match unix_impl::open_store(root, session_name, keep_spill, now) {
            Ok(active) => StoreState::Active(Box::new(active)),
            Err(reason) => StoreState::Unavailable(reason),
        };
        #[cfg(not(unix))]
        let state = {
            let _ = (root, session_name, keep_spill, now);
            StoreState::Unavailable(SpillSkipReason::UnsupportedPlatform)
        };
        Self {
            inner: Arc::new(SpillInner {
                state: std::sync::Mutex::new(state),
                limits: std::sync::Mutex::new(Limits::default()),
                history_delivery: std::sync::Mutex::new(None),
                session_id: session_id.to_string(),
                keep_spill,
                eval_events_path,
                reinspect_count: std::sync::atomic::AtomicU64::new(0),
            }),
        }
    }

    #[cfg(all(test, unix))]
    fn with_fixed_session_name(
        root: &Path,
        session_id: &str,
        session_name: &str,
        keep_spill: bool,
        now: SystemTime,
        eval_events_path: Option<PathBuf>,
    ) -> Self {
        Self::build(
            root,
            session_id,
            session_name,
            keep_spill,
            now,
            eval_events_path,
        )
    }

    pub fn handle(&self) -> SpillHandle {
        SpillHandle {
            store: self.clone(),
        }
    }

    pub fn clear_history_delivery(&self) {
        *lock(&self.inner.history_delivery) = None;
    }

    pub(crate) fn set_history_delivery(&self, delivery: SpillDelivery) {
        *lock(&self.inner.history_delivery) = Some(delivery);
    }

    pub(crate) fn take_history_delivery(&self) -> Option<SpillDelivery> {
        lock(&self.inner.history_delivery).take()
    }

    /// The canonical session spill directories passed to Bash confinement.
    pub fn allowed_read_dirs(&self) -> Vec<PathBuf> {
        #[cfg(unix)]
        {
            let guard = lock(&self.inner.state);
            match &*guard {
                StoreState::Active(active) => {
                    vec![active.bash_canonical.clone(), active.kev_canonical.clone()]
                }
                StoreState::Unavailable(_) => Vec::new(),
            }
        }
        #[cfg(not(unix))]
        {
            Vec::new()
        }
    }

    /// Display and canonical spill directories compared by output annotation.
    pub fn annotation_dirs(&self) -> Vec<PathBuf> {
        #[cfg(unix)]
        {
            let guard = lock(&self.inner.state);
            match &*guard {
                StoreState::Active(active) => vec![
                    active.bash_display.clone(),
                    active.bash_canonical.clone(),
                    active.kev_display.clone(),
                    active.kev_canonical.clone(),
                ],
                StoreState::Unavailable(_) => Vec::new(),
            }
        }
        #[cfg(not(unix))]
        {
            Vec::new()
        }
    }

    pub fn session_dir(&self) -> Option<PathBuf> {
        #[cfg(unix)]
        {
            let guard = lock(&self.inner.state);
            match &*guard {
                StoreState::Active(active) => Some(active.session_display.clone()),
                StoreState::Unavailable(_) => None,
            }
        }
        #[cfg(not(unix))]
        {
            None
        }
    }

    pub fn bash_dir(&self) -> Option<PathBuf> {
        #[cfg(unix)]
        {
            let guard = lock(&self.inner.state);
            match &*guard {
                StoreState::Active(active) => Some(active.bash_display.clone()),
                StoreState::Unavailable(_) => None,
            }
        }
        #[cfg(not(unix))]
        {
            None
        }
    }

    pub fn kev_dir(&self) -> Option<PathBuf> {
        #[cfg(unix)]
        {
            let guard = lock(&self.inner.state);
            match &*guard {
                StoreState::Active(active) => Some(active.kev_display.clone()),
                StoreState::Unavailable(_) => None,
            }
        }
        #[cfg(not(unix))]
        {
            None
        }
    }

    /// Saves one truncated Bash stream. Only callers that observed a truncated
    /// stream invoke this; the content is the full (already scrubbed) stream.
    pub fn save_bash(&self, stream: StreamKind, content: &str) -> SpillSave {
        self.save_bash_with_dropped(stream, content, 0, content.len() as u64, None)
    }

    /// Saves one truncated Bash stream whose source capture also dropped
    /// `dropped_bytes` from the middle of the stream. `captured_total_bytes`
    /// and `seam_line_cap_lines` come from the capture and the transformed
    /// stream's seam line, not recomputed from the scrubbed text.
    pub fn save_bash_with_dropped(
        &self,
        stream: StreamKind,
        content: &str,
        dropped_bytes: u64,
        captured_total_bytes: u64,
        seam_line_cap_lines: Option<usize>,
    ) -> SpillSave {
        let result = {
            #[cfg(unix)]
            {
                let mut state = lock(&self.inner.state);
                match &mut *state {
                    StoreState::Active(active) => save_bash_active(
                        &self.inner,
                        active,
                        BashSaveInput {
                            stream,
                            content,
                            dropped_bytes,
                            captured_total_bytes,
                            seam_line_cap_lines,
                        },
                    ),
                    StoreState::Unavailable(reason) => Err(*reason),
                }
            }
            #[cfg(not(unix))]
            {
                let _ = (
                    stream,
                    content,
                    dropped_bytes,
                    captured_total_bytes,
                    seam_line_cap_lines,
                );
                Err(SpillSkipReason::UnsupportedPlatform)
            }
        };
        finish_bash_save(&self.inner, stream, result)
    }

    /// Saves one small history-layer Bash stream under the same file name,
    /// permissions, limits and event as [`SpillStore::save_bash`]. A 193rd
    /// small save is refused with `SpillLimit` without marking the session
    /// exhausted, so the remaining slots stay for large streams and Kev blobs.
    pub fn save_history_stream(&self, stream: StreamKind, content: &str) -> SpillSave {
        let result = {
            #[cfg(unix)]
            {
                let mut state = lock(&self.inner.state);
                match &mut *state {
                    StoreState::Active(active) => {
                        save_history_active(&self.inner, active, stream, content)
                    }
                    StoreState::Unavailable(reason) => Err(*reason),
                }
            }
            #[cfg(not(unix))]
            {
                let _ = (stream, content);
                Err(SpillSkipReason::UnsupportedPlatform)
            }
        };
        finish_bash_save(&self.inner, stream, result)
    }

    /// Saves a Kev blob under `kev/`. Output larger than the per-file cap is
    /// not saved (Kev fail-open keeps line numbers aligned).
    pub fn save_kev_blob(&self, blob_id: &str, content: &str) -> Option<PathBuf> {
        if !valid_kev_blob_id(blob_id) {
            emit_skipped(
                self.inner.eval_events_path.as_deref(),
                SpillSkipReason::IoError,
            );
            return None;
        }
        if content.len() > FILE_LIMIT_BYTES {
            emit_skipped(
                self.inner.eval_events_path.as_deref(),
                SpillSkipReason::SpillLimit,
            );
            return None;
        }
        let result = {
            #[cfg(unix)]
            {
                let mut state = lock(&self.inner.state);
                match &mut *state {
                    StoreState::Active(active) => {
                        save_kev_active(&self.inner, active, blob_id, content)
                    }
                    StoreState::Unavailable(reason) => Err(*reason),
                }
            }
            #[cfg(not(unix))]
            {
                let _ = (blob_id, content);
                Err(SpillSkipReason::UnsupportedPlatform)
            }
        };
        match result {
            Ok(path) => Some(path),
            Err(reason) => {
                emit_skipped(self.inner.eval_events_path.as_deref(), reason);
                None
            }
        }
    }

    /// Whether an argument string mentions this session's `kev/` directory.
    pub fn kev_reinspect_matches(&self, text: &str) -> bool {
        #[cfg(unix)]
        {
            let guard = lock(&self.inner.state);
            let StoreState::Active(active) = &*guard else {
                return false;
            };
            contains_dir_prefix(text, &active.kev_display)
                || contains_dir_prefix(text, &active.kev_canonical)
        }
        #[cfg(not(unix))]
        {
            let _ = text;
            false
        }
    }

    /// Emits `bash_output_spill_reinspect` when a successful Bash call mentions
    /// this session's `bash/` directory.
    pub fn note_bash_reinspect(
        &self,
        command: &str,
        returned_bytes: usize,
        eval_events_path: Option<&Path>,
    ) {
        #[cfg(unix)]
        let matched = {
            let guard = lock(&self.inner.state);
            let StoreState::Active(active) = &*guard else {
                return;
            };
            contains_dir_prefix(command, &active.bash_display)
                || contains_dir_prefix(command, &active.bash_canonical)
        };
        #[cfg(not(unix))]
        let matched = {
            let _ = command;
            false
        };
        if !matched {
            return;
        }
        let count = self
            .inner
            .reinspect_count
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        let path = eval_events_path.or(self.inner.eval_events_path.as_deref());
        crate::eval_events::emit(
            path,
            serde_json::json!({
                "event": "bash_output_spill_reinspect",
                "tool": "Bash",
                "session_id": self.inner.session_id.as_str(),
                "reinspect_count": count,
                "returned_bytes": returned_bytes,
            }),
        );
    }
}

impl Drop for SpillInner {
    fn drop(&mut self) {
        if self.keep_spill {
            return;
        }
        #[cfg(unix)]
        {
            let mut guard = lock(&self.state);
            let StoreState::Active(active) = &mut *guard else {
                return;
            };
            if unix_impl::cleanup_active(active).is_err() {
                let path = self.eval_events_path.clone();
                drop(guard);
                emit_skipped(path.as_deref(), SpillSkipReason::CleanupUnsafe);
            }
        }
    }
}

fn emit_spilled(
    path: Option<&Path>,
    stream: StreamKind,
    bytes: u64,
    lines: usize,
    file_truncated: bool,
    session_total_bytes: u64,
    spill_index: u64,
) {
    crate::eval_events::emit(
        path,
        serde_json::json!({
            "event": "bash_output_spilled",
            "stream": stream.as_str(),
            "bytes": bytes,
            "lines": lines,
            "file_truncated": file_truncated,
            "session_total_bytes": session_total_bytes,
            "spill_index": spill_index,
        }),
    );
}

fn emit_skipped(path: Option<&Path>, reason: SpillSkipReason) {
    crate::eval_events::emit(
        path,
        serde_json::json!({
            "event": "bash_output_spill_skipped",
            "reason": reason.as_str(),
        }),
    );
}

struct PendingSaved {
    path: PathBuf,
    file_truncated: bool,
    original_bytes: usize,
    original_lines: usize,
    saved_head_lines: usize,
    session_total_bytes: u64,
    spill_index: u64,
    dropped_bytes: u64,
    captured_total_bytes: u64,
    original_head_lines: Option<usize>,
}

fn finish_bash_save(
    inner: &SpillInner,
    stream: StreamKind,
    result: Result<PendingSaved, SpillSkipReason>,
) -> SpillSave {
    match result {
        Ok(saved) => {
            emit_spilled(
                inner.eval_events_path.as_deref(),
                stream,
                saved.captured_total_bytes,
                saved.original_lines,
                saved.file_truncated,
                saved.session_total_bytes,
                saved.spill_index,
            );
            SpillSave::Saved(SavedSpill {
                path: saved.path,
                file_truncated: saved.file_truncated,
                original_bytes: saved.original_bytes,
                original_lines: saved.original_lines,
                saved_head_lines: saved.saved_head_lines,
                spill_index: saved.spill_index,
                dropped_bytes: saved.dropped_bytes,
                captured_total_bytes: saved.captured_total_bytes,
                original_head_lines: saved.original_head_lines,
            })
        }
        Err(reason) => {
            emit_skipped(inner.eval_events_path.as_deref(), reason);
            SpillSave::Skipped(reason)
        }
    }
}

#[cfg(unix)]
struct BashSaveInput<'a> {
    stream: StreamKind,
    content: &'a str,
    dropped_bytes: u64,
    captured_total_bytes: u64,
    seam_line_cap_lines: Option<usize>,
}

#[cfg(unix)]
fn save_bash_active(
    inner: &SpillInner,
    active: &ActiveDirs,
    input: BashSaveInput<'_>,
) -> Result<PendingSaved, SpillSkipReason> {
    save_bash_active_inner(inner, active, input, false)
}

#[cfg(unix)]
fn save_history_active(
    inner: &SpillInner,
    active: &ActiveDirs,
    stream: StreamKind,
    content: &str,
) -> Result<PendingSaved, SpillSkipReason> {
    save_bash_active_inner(
        inner,
        active,
        BashSaveInput {
            stream,
            content,
            dropped_bytes: 0,
            captured_total_bytes: content.len() as u64,
            seam_line_cap_lines: None,
        },
        true,
    )
}

#[cfg(unix)]
fn save_bash_active_inner(
    inner: &SpillInner,
    active: &ActiveDirs,
    input: BashSaveInput<'_>,
    history: bool,
) -> Result<PendingSaved, SpillSkipReason> {
    let BashSaveInput {
        stream,
        content,
        dropped_bytes,
        captured_total_bytes,
        seam_line_cap_lines,
    } = input;
    if dropped_bytes > 0 && content.len() <= FILE_LIMIT_BYTES {
        return Err(SpillSkipReason::SpillLimit);
    }
    let (payload, file_truncated, head_lines) = file_payload(content, dropped_bytes);
    let original_head_lines = if dropped_bytes > 0 {
        seam_line_cap_lines.and_then(|cap| {
            let lines = head_lines.min(cap);
            (lines > 0).then_some(lines)
        })
    } else {
        Some(head_lines)
    };
    let write_len = payload.len() as u64;
    let mut limits = lock(&inner.limits);
    if history && limits.history_file_count >= HISTORY_FILE_LIMIT {
        return Err(SpillSkipReason::SpillLimit);
    }
    if !reserve_limit(&mut limits, write_len) {
        return Err(SpillSkipReason::SpillLimit);
    }
    let mut index = limits.bash_next_index.max(1);
    let (name, file) = loop {
        let name = format!("{index:03}-{}.log", stream.as_str());
        match unix_impl::open_new_file(&active.bash, &name) {
            Ok(file) => break (name, file),
            Err(err) if err.raw_os_error() == Some(libc::EEXIST) => {
                index = index.saturating_add(1);
            }
            Err(_) => return Err(SpillSkipReason::IoError),
        }
    };
    if unix_impl::write_all(&file, payload.as_bytes()).is_err() {
        unix_impl::remove_entry(&active.bash, &name);
        return Err(SpillSkipReason::IoError);
    }
    limits.bash_next_index = index.saturating_add(1);
    commit_limit(&mut limits, write_len);
    if history {
        limits.history_file_count = limits.history_file_count.saturating_add(1);
    }
    let total = limits.total_bytes;
    drop(limits);
    Ok(PendingSaved {
        path: active.bash_display.join(name),
        file_truncated,
        original_bytes: content.len(),
        original_lines: content.lines().count(),
        saved_head_lines: head_lines,
        session_total_bytes: total,
        spill_index: index,
        dropped_bytes,
        captured_total_bytes,
        original_head_lines,
    })
}

#[cfg(unix)]
fn save_kev_active(
    inner: &SpillInner,
    active: &ActiveDirs,
    blob_id: &str,
    content: &str,
) -> Result<PathBuf, SpillSkipReason> {
    let write_len = content.len() as u64;
    let mut limits = lock(&inner.limits);
    if !reserve_limit(&mut limits, write_len) {
        return Err(SpillSkipReason::SpillLimit);
    }
    let (prefix, mut number, width) = match split_trailing_number(blob_id) {
        Some((prefix, number)) => {
            let width = blob_id.len() - prefix.len();
            (prefix, number, width)
        }
        None => (blob_id.to_string(), 1, 0),
    };
    let (name, file) = loop {
        let name = if width == 0 {
            if number == 1 {
                format!("{prefix}.log")
            } else {
                format!("{prefix}_{number}.log")
            }
        } else {
            format!("{prefix}{number:0width$}.log")
        };
        match unix_impl::open_new_file(&active.kev, &name) {
            Ok(file) => break (name, file),
            Err(err) if err.raw_os_error() == Some(libc::EEXIST) => {
                number = number.saturating_add(1);
            }
            Err(_) => return Err(SpillSkipReason::IoError),
        }
    };
    if unix_impl::write_all(&file, content.as_bytes()).is_err() {
        unix_impl::remove_entry(&active.kev, &name);
        return Err(SpillSkipReason::IoError);
    }
    commit_limit(&mut limits, write_len);
    drop(limits);
    Ok(active.kev_display.join(name))
}

fn reserve_limit(limits: &mut Limits, write_len: u64) -> bool {
    if limits.exhausted
        || limits.file_count >= SESSION_FILE_LIMIT
        || limits.total_bytes.saturating_add(write_len) > SESSION_TOTAL_LIMIT_BYTES
    {
        limits.exhausted = true;
        return false;
    }
    true
}

fn commit_limit(limits: &mut Limits, write_len: u64) {
    limits.total_bytes = limits.total_bytes.saturating_add(write_len);
    limits.file_count = limits.file_count.saturating_add(1);
}

fn split_trailing_number(value: &str) -> Option<(String, u64)> {
    let digits_start = value
        .bytes()
        .rev()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if digits_start == 0 || digits_start == value.len() {
        return None;
    }
    let split = value.len() - digits_start;
    let number = value[split..].parse().ok()?;
    Some((value[..split].to_string(), number))
}

fn valid_kev_blob_id(blob_id: &str) -> bool {
    !blob_id.is_empty()
        && !blob_id.contains('/')
        && !blob_id.contains('\0')
        && !blob_id.contains("..")
}

/// Builds the bytes written for a Bash spill file, truncating above 4 MiB to
/// first 2 MiB + one marker line + last 2 MiB. Returns `(payload, truncated,
/// head_lines)`.
fn file_payload(content: &str, dropped_bytes: u64) -> (String, bool, usize) {
    if content.len() <= FILE_LIMIT_BYTES {
        return (content.to_string(), false, content.lines().count());
    }
    let parts = crate::util::head_tail_excerpt_parts(
        content,
        FILE_LIMIT_BYTES,
        FILE_HEAD_BYTES,
        "spill file truncated",
    );
    let (Some(marker_range), Some((first, last))) = (parts.marker, parts.omitted_lines) else {
        return (content.to_string(), false, content.lines().count());
    };
    let omitted_bytes = parts.omitted_bytes;
    let replacement = if dropped_bytes > 0 {
        dropped_stream_marker("spill file truncated", dropped_bytes)
    } else {
        format!(
            "[commandagent: spill file truncated: original lines {first}-{last} ({omitted_bytes} bytes) not saved]"
        )
    };
    let head_text = &parts.text[..marker_range.start];
    let mut payload = String::with_capacity(parts.text.len() + replacement.len());
    payload.push_str(head_text);
    payload.push_str(&replacement);
    payload.push_str(&parts.text[marker_range.end..]);
    let head_lines = content[..parts.head_len]
        .bytes()
        .filter(|byte| *byte == b'\n')
        .count();
    (payload, true, head_lines)
}

fn safe_session_component(session_id: &str) -> String {
    let mapped: String = session_id
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
                ch
            } else {
                '_'
            }
        })
        .take(96)
        .collect();
    if mapped.is_empty() {
        "default".to_string()
    } else {
        mapped
    }
}

fn random_suffix() -> String {
    let uuid = uuid::Uuid::now_v7();
    let bytes = uuid.as_bytes();
    format!(
        "{:02x}{:02x}{:02x}{:02x}",
        bytes[12], bytes[13], bytes[14], bytes[15]
    )
}

fn contains_dir_prefix(text: &str, dir: &Path) -> bool {
    let prefix = format!("{}/", dir.display());
    text.contains(&prefix)
}

fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(unix)]
mod unix_impl {
    use std::ffi::{CStr, CString, OsStr, OsString};
    use std::fs::File;
    use std::io::{self, Write as _};
    use std::os::fd::{AsRawFd, FromRawFd, RawFd};
    use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
    use std::os::unix::fs::MetadataExt as _;
    use std::path::Path;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    use super::SpillSkipReason;

    const CLEANUP_AGE: Duration = Duration::from_secs(24 * 60 * 60);

    pub(super) struct ActiveDirs {
        pub(super) session_display: PathBuf,
        pub(super) bash_display: PathBuf,
        pub(super) kev_display: PathBuf,
        pub(super) bash_canonical: PathBuf,
        pub(super) kev_canonical: PathBuf,
        pub(super) session_name: String,
        pub(super) _root: File,
        pub(super) s: File,
        pub(super) session: File,
        pub(super) bash: File,
        pub(super) kev: File,
        pub(super) session_identity: (u64, u64),
        pub(super) bash_identity: (u64, u64),
        pub(super) kev_identity: (u64, u64),
    }

    fn effective_uid() -> u32 {
        // SAFETY: geteuid takes no arguments and has no preconditions.
        unsafe { libc::geteuid() }
    }

    fn open_dir_path(path: &Path, create: bool) -> io::Result<File> {
        let cpath = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: cpath is NUL-terminated and outlives the call.
        let fd = unsafe { libc::open(cpath.as_ptr(), flags) };
        if fd >= 0 {
            // SAFETY: open returned a fresh valid fd owned by this function.
            return Ok(unsafe { File::from_raw_fd(fd) });
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::ENOENT) || !create {
            return Err(err);
        }
        // SAFETY: cpath is a valid NUL-terminated path.
        let rc = unsafe { libc::mkdir(cpath.as_ptr(), 0o700) };
        if rc != 0 {
            let mkdir_err = io::Error::last_os_error();
            if mkdir_err.raw_os_error() != Some(libc::EEXIST) {
                return Err(mkdir_err);
            }
        }
        // SAFETY: cpath is NUL-terminated and outlives the call.
        let fd = unsafe { libc::open(cpath.as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: open returned a fresh valid fd owned by this function.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    fn open_dir_at(dir: &File, name: &CStr, create: bool) -> io::Result<File> {
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: the directory fd is owned by `dir`; name is NUL-terminated.
        let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags) };
        if fd >= 0 {
            // SAFETY: openat returned a fresh valid fd owned by this function.
            return Ok(unsafe { File::from_raw_fd(fd) });
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::ENOENT) || !create {
            return Err(err);
        }
        // SAFETY: the directory fd is owned by `dir`; name is NUL-terminated.
        let rc = unsafe { libc::mkdirat(dir.as_raw_fd(), name.as_ptr(), 0o700) };
        if rc != 0 {
            let mkdir_err = io::Error::last_os_error();
            if mkdir_err.raw_os_error() != Some(libc::EEXIST) {
                return Err(mkdir_err);
            }
        }
        // SAFETY: the directory fd is owned by `dir`; name is NUL-terminated.
        let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: openat returned a fresh valid fd owned by this function.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    fn verify_dir(file: &File) -> Result<(u64, u64), ()> {
        let metadata = file.metadata().map_err(|_| ())?;
        let mode = metadata.mode();
        if !metadata.file_type().is_dir() || metadata.uid() != effective_uid() || mode & 0o077 != 0
        {
            return Err(());
        }
        Ok((metadata.dev(), metadata.ino()))
    }

    fn open_error_reason(err: &io::Error) -> SpillSkipReason {
        match err.raw_os_error() {
            Some(libc::ELOOP) | Some(libc::ENOTDIR) => SpillSkipReason::UnsafeDir,
            _ => SpillSkipReason::IoError,
        }
    }

    fn cstring_name(name: &OsStr) -> io::Result<CString> {
        CString::new(name.as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
    }

    fn normalize_root_path(path: &Path) -> Result<PathBuf, SpillSkipReason> {
        let mut bytes = path.as_os_str().as_bytes().to_vec();
        if bytes.is_empty() {
            return Err(SpillSkipReason::IoError);
        }
        while bytes.len() > 1 && bytes.ends_with(b"/") {
            bytes.pop();
        }
        let last_component = match bytes.iter().rposition(|byte| *byte == b'/') {
            Some(index) => &bytes[index + 1..],
            None => &bytes[..],
        };
        if last_component == b"." || last_component == b".." {
            return Err(SpillSkipReason::UnsafeDir);
        }
        Ok(PathBuf::from(OsString::from_vec(bytes)))
    }

    pub(super) fn open_store(
        root_path: &Path,
        session_name: &str,
        keep_spill: bool,
        now: SystemTime,
    ) -> Result<ActiveDirs, SpillSkipReason> {
        let root_path = normalize_root_path(root_path)?;
        let root = open_dir_path(&root_path, true).map_err(|err| open_error_reason(&err))?;
        verify_dir(&root).map_err(|_| SpillSkipReason::UnsafeDir)?;

        let s_name = cstring_name(OsStr::new("s")).map_err(|_| SpillSkipReason::IoError)?;
        let s = open_dir_at(&root, &s_name, true).map_err(|err| open_error_reason(&err))?;
        verify_dir(&s).map_err(|_| SpillSkipReason::UnsafeDir)?;

        if !keep_spill {
            let _ = cleanup_stale_sessions(&s, now);
        }

        let session_name_c =
            cstring_name(OsStr::new(session_name)).map_err(|_| SpillSkipReason::IoError)?;
        let session =
            open_dir_at(&s, &session_name_c, true).map_err(|err| open_error_reason(&err))?;
        let session_identity = verify_dir(&session).map_err(|_| SpillSkipReason::UnsafeDir)?;

        let bash_name = cstring_name(OsStr::new("bash")).map_err(|_| SpillSkipReason::IoError)?;
        let bash =
            open_dir_at(&session, &bash_name, true).map_err(|err| open_error_reason(&err))?;
        let bash_identity = verify_dir(&bash).map_err(|_| SpillSkipReason::UnsafeDir)?;

        let kev_name = cstring_name(OsStr::new("kev")).map_err(|_| SpillSkipReason::IoError)?;
        let kev = open_dir_at(&session, &kev_name, true).map_err(|err| open_error_reason(&err))?;
        let kev_identity = verify_dir(&kev).map_err(|_| SpillSkipReason::UnsafeDir)?;

        let s_display = root_path.join("s");
        let session_display = s_display.join(session_name);
        let bash_display = session_display.join("bash");
        let kev_display = session_display.join("kev");
        let bash_canonical = bash_display
            .canonicalize()
            .unwrap_or_else(|_| bash_display.clone());
        let kev_canonical = kev_display
            .canonicalize()
            .unwrap_or_else(|_| kev_display.clone());

        Ok(ActiveDirs {
            session_display,
            bash_display,
            kev_display,
            bash_canonical,
            kev_canonical,
            session_name: session_name.to_string(),
            _root: root,
            s,
            session,
            bash,
            kev,
            session_identity,
            bash_identity,
            kev_identity,
        })
    }

    pub(super) fn open_new_file(dir: &File, name: &str) -> io::Result<File> {
        let cname = CString::new(name.as_bytes())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let flags =
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: the directory fd is owned by `dir`; cname is NUL-terminated.
        let fd = unsafe { libc::openat(dir.as_raw_fd(), cname.as_ptr(), flags, 0o600) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: openat returned a fresh valid fd owned by this function.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    pub(super) fn write_all(file: &File, bytes: &[u8]) -> io::Result<()> {
        let mut borrowed = file;
        borrowed.write_all(bytes)?;
        borrowed.flush()
    }

    pub(super) fn remove_entry(dir: &File, name: &str) {
        let Ok(cname) = CString::new(name.as_bytes()) else {
            return;
        };
        // SAFETY: the directory fd is owned by `dir`; cname is NUL-terminated.
        let _ = unsafe { libc::unlinkat(dir.as_raw_fd(), cname.as_ptr(), 0) };
    }

    fn stat_entry(fd: RawFd, name: &CStr) -> io::Result<libc::stat> {
        // SAFETY: an all-zero `stat` is a valid value of this plain struct.
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: fd is a valid directory fd; name is NUL-terminated; stat is writable.
        let rc =
            unsafe { libc::fstatat(fd, name.as_ptr(), &raw mut stat, libc::AT_SYMLINK_NOFOLLOW) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(stat)
    }

    fn entry_is_private_dir_owned(stat: &libc::stat) -> bool {
        stat.st_mode & libc::S_IFMT == libc::S_IFDIR
            && stat.st_uid == effective_uid()
            && stat.st_mode & 0o077 == 0
    }

    fn entry_is_regular_owned(stat: &libc::stat) -> bool {
        stat.st_mode & libc::S_IFMT == libc::S_IFREG && stat.st_uid == effective_uid()
    }

    #[allow(
        clippy::unnecessary_cast,
        reason = "the width of st_dev and st_ino differs between platforms"
    )]
    fn entry_identity(stat: &libc::stat) -> (u64, u64) {
        (stat.st_dev as u64, stat.st_ino as u64)
    }

    fn read_dir_names(fd: RawFd) -> io::Result<Vec<CString>> {
        // SAFETY: fd is an open directory fd; F_DUPFD_CLOEXEC duplicates it
        // with close-on-exec set and leaves the original open.
        let dup_fd = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
        if dup_fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: dup_fd is a valid directory fd; fdopendir takes ownership on success.
        let dir = unsafe { libc::fdopendir(dup_fd) };
        if dir.is_null() {
            let err = io::Error::last_os_error();
            // SAFETY: fdopendir failed, so dup_fd is still owned by this function.
            unsafe { libc::close(dup_fd) };
            return Err(err);
        }
        // SAFETY: dir is a valid DIR stream owned by this function; the
        // duplicate shares the directory offset, so rewind before reading.
        unsafe { libc::rewinddir(dir) };
        let mut names = Vec::new();
        loop {
            // SAFETY: dir is a valid DIR stream; readdir returns a pointer valid
            // until the next call on the same stream.
            let entry = unsafe { libc::readdir(dir) };
            if entry.is_null() {
                break;
            }
            // SAFETY: d_name is NUL-terminated inside the dirent returned above.
            let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
            let bytes = name.to_bytes();
            if bytes == b"." || bytes == b".." {
                continue;
            }
            names.push(name.to_owned());
        }
        // SAFETY: dir is owned by this function.
        unsafe { libc::closedir(dir) };
        Ok(names)
    }

    fn unlink_at(dir: &File, name: &CStr, flags: libc::c_int) -> io::Result<()> {
        // SAFETY: the directory fd is owned by `dir`; name is NUL-terminated.
        let rc = unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), flags) };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    fn list_owned_files(
        dir: &File,
        identity: (u64, u64),
        parent: &File,
        entry_name: &CStr,
    ) -> Result<Vec<CString>, ()> {
        let names = read_dir_names(dir.as_raw_fd()).map_err(|_| ())?;
        let mut to_remove = Vec::with_capacity(names.len());
        for name in names {
            let stat = stat_entry(dir.as_raw_fd(), &name).map_err(|_| ())?;
            if !entry_is_regular_owned(&stat) {
                return Err(());
            }
            to_remove.push(name);
        }
        let stat = stat_entry(parent.as_raw_fd(), entry_name).map_err(|_| ())?;
        if !entry_is_private_dir_owned(&stat) || entry_identity(&stat) != identity {
            return Err(());
        }
        Ok(to_remove)
    }

    fn remove_listed_files(dir: &File, names: Vec<CString>) -> Result<(), ()> {
        for name in names {
            unlink_at(dir, &name, 0).map_err(|_| ())?;
        }
        Ok(())
    }

    pub(super) fn cleanup_active(active: &mut ActiveDirs) -> Result<(), ()> {
        let bash_name = CString::new("bash").map_err(|_| ())?;
        let kev_name = CString::new("kev").map_err(|_| ())?;
        let bash_files = list_owned_files(
            &active.bash,
            active.bash_identity,
            &active.session,
            &bash_name,
        )?;
        let kev_files =
            list_owned_files(&active.kev, active.kev_identity, &active.session, &kev_name)?;
        let session_name = CString::new(active.session_name.as_bytes()).map_err(|_| ())?;
        let stat = stat_entry(active.s.as_raw_fd(), &session_name).map_err(|_| ())?;
        if !entry_is_private_dir_owned(&stat) || entry_identity(&stat) != active.session_identity {
            return Err(());
        }
        remove_listed_files(&active.bash, bash_files)?;
        remove_listed_files(&active.kev, kev_files)?;
        unlink_at(&active.session, &bash_name, libc::AT_REMOVEDIR).map_err(|_| ())?;
        unlink_at(&active.session, &kev_name, libc::AT_REMOVEDIR).map_err(|_| ())?;
        unlink_at(&active.s, &session_name, libc::AT_REMOVEDIR).map_err(|_| ())?;
        Ok(())
    }

    fn name_matches_stale_pattern(name: &str) -> bool {
        let Some((prefix, suffix)) = name.rsplit_once('-') else {
            return false;
        };
        if suffix.len() != 8
            || !suffix
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return false;
        }
        !prefix.is_empty()
            && prefix.len() <= 96
            && prefix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    }

    fn older_than(file: &File, now: SystemTime) -> bool {
        let Ok(modified) = file.metadata().and_then(|metadata| metadata.modified()) else {
            return false;
        };
        now.duration_since(modified)
            .map(|age| age > CLEANUP_AGE)
            .unwrap_or(false)
    }

    fn cleanup_stale_sessions(s: &File, now: SystemTime) -> Result<(), ()> {
        let names = read_dir_names(s.as_raw_fd()).map_err(|_| ())?;
        for name in names {
            let Ok(name_text) = name.to_str() else {
                continue;
            };
            if !name_matches_stale_pattern(name_text) {
                continue;
            }
            let Ok(session) = open_dir_at(s, &name, false) else {
                continue;
            };
            let Ok(session_identity) = verify_dir(&session) else {
                continue;
            };
            let Ok(session_entries) = read_dir_names(session.as_raw_fd()) else {
                continue;
            };
            if session_entries
                .iter()
                .any(|entry| !matches!(entry.to_bytes(), b"bash" | b"kev"))
            {
                continue;
            }
            let Ok(bash_name) = CString::new("bash") else {
                continue;
            };
            let Ok(kev_name) = CString::new("kev") else {
                continue;
            };
            let Ok(bash) = open_dir_at(&session, &bash_name, false) else {
                continue;
            };
            let Ok(bash_identity) = verify_dir(&bash) else {
                continue;
            };
            let Ok(kev) = open_dir_at(&session, &kev_name, false) else {
                continue;
            };
            let Ok(kev_identity) = verify_dir(&kev) else {
                continue;
            };
            if !older_than(&session, now) || !older_than(&bash, now) || !older_than(&kev, now) {
                continue;
            }
            let Ok(bash_files) = list_owned_files(&bash, bash_identity, &session, &bash_name)
            else {
                continue;
            };
            let Ok(kev_files) = list_owned_files(&kev, kev_identity, &session, &kev_name) else {
                continue;
            };
            let stat = match stat_entry(s.as_raw_fd(), &name) {
                Ok(stat) => stat,
                Err(_) => continue,
            };
            if !entry_is_private_dir_owned(&stat) || entry_identity(&stat) != session_identity {
                continue;
            }
            if remove_listed_files(&bash, bash_files).is_err()
                || remove_listed_files(&kev, kev_files).is_err()
                || unlink_at(&session, &bash_name, libc::AT_REMOVEDIR).is_err()
                || unlink_at(&session, &kev_name, libc::AT_REMOVEDIR).is_err()
            {
                continue;
            }
            let _ = unlink_at(s, &name, libc::AT_REMOVEDIR);
        }
        Ok(())
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    use std::time::{Duration, SystemTime};

    fn unit_root() -> tempfile::TempDir {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/issue1416-unit-tests");
        fs::create_dir_all(&base).unwrap();
        tempfile::tempdir_in(base).unwrap()
    }

    fn make_dir(path: &Path, mode: u32) {
        fs::DirBuilder::new().mode(mode).create(path).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn set_mtime(path: &Path, time: SystemTime) {
        let file = fs::File::open(path).unwrap();
        file.set_times(fs::FileTimes::new().set_modified(time))
            .unwrap();
    }

    fn mode_of(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn event_lines(path: &Path) -> Vec<serde_json::Value> {
        fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn quote_spill_path_quotes_only_outside_the_safe_set() {
        assert_eq!(quote_spill_path("/tmp/a-1_b/c.log"), "/tmp/a-1_b/c.log");
        assert_eq!(quote_spill_path("/tmp/a b/c.log"), "'/tmp/a b/c.log'");
        assert_eq!(quote_spill_path("/tmp/a'b"), "'/tmp/a'\\''b'");
    }

    #[test]
    fn skip_reason_names_match_the_event_contract() {
        for (reason, expected) in [
            (SpillSkipReason::UnsafeDir, "unsafe_dir"),
            (SpillSkipReason::SpillLimit, "spill_limit"),
            (SpillSkipReason::IoError, "io_error"),
            (SpillSkipReason::UnsupportedPlatform, "unsupported_platform"),
            (SpillSkipReason::CleanupUnsafe, "cleanup_unsafe"),
        ] {
            assert_eq!(reason.as_str(), expected);
        }
    }

    #[test]
    fn guidance_texts_name_the_path_and_ranges() {
        let path = Path::new("/tmp/commandagent-501/s/x-0123abcd/bash/001-stdout.log");
        assert_eq!(
            saved_guidance(path, 501, 4_000),
            "full output saved to /tmp/commandagent-501/s/x-0123abcd/bash/001-stdout.log; read the omitted lines with sed -n '501,700p' /tmp/commandagent-501/s/x-0123abcd/bash/001-stdout.log or grep -n PATTERN /tmp/commandagent-501/s/x-0123abcd/bash/001-stdout.log (at most 200 lines per call)"
        );
        assert_eq!(
            saved_guidance(path, 501, 550),
            "full output saved to /tmp/commandagent-501/s/x-0123abcd/bash/001-stdout.log; read the omitted lines with sed -n '501,550p' /tmp/commandagent-501/s/x-0123abcd/bash/001-stdout.log or grep -n PATTERN /tmp/commandagent-501/s/x-0123abcd/bash/001-stdout.log (at most 200 lines per call)"
        );
        assert_eq!(
            truncated_file_guidance(path, 5_000_000, 2_048),
            "truncated output (first 2 MiB and last 2 MiB of 5000000 bytes) saved to /tmp/commandagent-501/s/x-0123abcd/bash/001-stdout.log; original lines 1-2048 keep their numbers, the gap is marked in the file; use grep -n PATTERN /tmp/commandagent-501/s/x-0123abcd/bash/001-stdout.log"
        );
        assert_eq!(
            byte_saved_guidance(path, 8_001, 26_000),
            "full output saved to /tmp/commandagent-501/s/x-0123abcd/bash/001-stdout.log; read the omitted bytes with tail -c +8001 /tmp/commandagent-501/s/x-0123abcd/bash/001-stdout.log | head -c 26000 or grep -n -o PATTERN /tmp/commandagent-501/s/x-0123abcd/bash/001-stdout.log"
        );
        for (reason, expected) in [
            (SpillSkipReason::UnsafeDir, "unsafe_dir"),
            (SpillSkipReason::SpillLimit, "spill_limit"),
            (SpillSkipReason::IoError, "io_error"),
            (SpillSkipReason::UnsupportedPlatform, "unsupported_platform"),
        ] {
            assert_eq!(
                not_saved_guidance(reason),
                format!("full output not saved: {expected}")
            );
        }
    }

    #[test]
    fn bash_spill_saves_full_stream_at_0600_with_event_fields() {
        let temp = unit_root();
        let root = temp.path().join("root");
        let events = temp.path().join("events.jsonl");
        let store =
            SpillStore::with_root(&root, "sid", false, SystemTime::now(), Some(events.clone()));
        let content: String = (1..=2_000)
            .map(|line| format!("line {line:04}\n"))
            .collect();
        let save = store.save_bash(StreamKind::Stdout, &content);
        let SpillSave::Saved(saved) = save else {
            panic!("expected saved spill");
        };
        assert!(!saved.file_truncated);
        assert_eq!(saved.original_bytes, content.len());
        assert_eq!(saved.original_lines, 2_000);
        assert_eq!(saved.spill_index, 1);
        assert!(saved.path.starts_with(store.bash_dir().unwrap()));
        assert_eq!(fs::read_to_string(&saved.path).unwrap(), content);
        assert_eq!(mode_of(&saved.path), 0o600);

        let events = event_lines(&events);
        let spilled: Vec<_> = events
            .iter()
            .filter(|event| event["event"] == "bash_output_spilled")
            .collect();
        assert_eq!(spilled.len(), 1, "{events:?}");
        let event = spilled[0];
        assert_eq!(event["stream"], "stdout");
        assert_eq!(event["bytes"], content.len());
        assert_eq!(event["lines"], 2_000);
        assert_eq!(event["file_truncated"], false);
        assert_eq!(event["session_total_bytes"], content.len());
        assert_eq!(event["spill_index"], 1);
        assert!(event.get("path").is_none(), "{event}");
    }

    #[test]
    fn bash_spill_truncates_the_file_above_four_mib_with_head_tail_and_marker() {
        let temp = unit_root();
        let root = temp.path().join("root");
        let events = temp.path().join("events.jsonl");
        let store =
            SpillStore::with_root(&root, "sid", false, SystemTime::now(), Some(events.clone()));
        let line = format!("{}\n", "x".repeat(1023));
        let mut content = String::with_capacity(line.len() * 4_200);
        for _ in 0..4_200 {
            content.push_str(&line);
        }
        assert!(content.len() > FILE_LIMIT_BYTES);
        let total_lines = content.lines().count();
        let save = store.save_bash(StreamKind::Stderr, &content);
        let SpillSave::Saved(saved) = save else {
            panic!("expected saved spill");
        };
        assert!(saved.file_truncated);
        assert_eq!(saved.original_bytes, content.len());
        assert_eq!(saved.original_lines, total_lines);
        assert_eq!(mode_of(&saved.path), 0o600);
        let saved_text = fs::read_to_string(&saved.path).unwrap();
        let marker_start = saved_text.find("[commandagent:").expect("marker");
        let marker_end = saved_text[marker_start..]
            .find('\n')
            .map(|offset| marker_start + offset)
            .unwrap();
        let marker = &saved_text[marker_start..marker_end];
        let head = &saved_text[..marker_start];
        let tail = &saved_text[marker_end + 1..];
        let head_lines = head.lines().count();
        let tail_lines = tail.lines().count();
        let first = head_lines + 1;
        let last = total_lines - tail_lines;
        let omitted_bytes = content.len() - head.len() - tail.len();
        assert_eq!(
            marker,
            format!(
                "[commandagent: spill file truncated: original lines {first}-{last} ({omitted_bytes} bytes) not saved]"
            )
        );
        assert_eq!(saved.saved_head_lines, head_lines);
        assert_eq!(head, &content[..head.len()]);
        assert_eq!(tail, &content[content.len() - tail.len()..]);
        assert!(
            saved_text.len() <= FILE_LIMIT_BYTES + marker.len() + 2,
            "saved {} bytes",
            saved_text.len()
        );
        let guidance =
            truncated_file_guidance(&saved.path, saved.original_bytes, saved.saved_head_lines);
        assert!(guidance.contains(&format!(
            "(first 2 MiB and last 2 MiB of {} bytes)",
            content.len()
        )));
        assert!(guidance.contains(&format!("original lines 1-{head_lines} keep their numbers")));
        let events = event_lines(&events);
        let spilled = events
            .iter()
            .find(|event| event["event"] == "bash_output_spilled")
            .expect("spilled event");
        assert_eq!(spilled["file_truncated"], true);
        assert_eq!(spilled["stream"], "stderr");
        assert_eq!(spilled["session_total_bytes"], saved_text.len());
    }

    #[test]
    fn bash_spill_numbering_advances_past_existing_files() {
        let temp = unit_root();
        let root = temp.path().join("root");
        let events = temp.path().join("events.jsonl");
        let store =
            SpillStore::with_root(&root, "sid", false, SystemTime::now(), Some(events.clone()));
        let bash_dir = store.bash_dir().unwrap();
        fs::write(bash_dir.join("001-stdout.log"), "existing").unwrap();
        let first = match store.save_bash(StreamKind::Stdout, "fresh\n") {
            SpillSave::Saved(saved) => saved,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            first.path.file_name().and_then(|name| name.to_str()),
            Some("002-stdout.log")
        );
        assert_eq!(first.spill_index, 2);
        assert_eq!(
            fs::read_to_string(bash_dir.join("001-stdout.log")).unwrap(),
            "existing"
        );
        assert_eq!(fs::read_to_string(&first.path).unwrap(), "fresh\n");
        let second = match store.save_bash(StreamKind::Stdout, "next\n") {
            SpillSave::Saved(saved) => saved,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            second.path.file_name().and_then(|name| name.to_str()),
            Some("003-stdout.log")
        );
        let third = match store.save_bash(StreamKind::Stderr, "err\n") {
            SpillSave::Saved(saved) => saved,
            other => panic!("{other:?}"),
        };
        assert!(
            third.path.to_string_lossy().ends_with("-stderr.log"),
            "{}",
            third.path.display()
        );
        let events = event_lines(&events);
        assert!(
            events
                .iter()
                .any(|event| event["event"] == "bash_output_spilled" && event["spill_index"] == 2)
        );
    }

    #[test]
    fn spill_limit_stops_after_256_files() {
        let temp = unit_root();
        let root = temp.path().join("root");
        let store = SpillStore::with_root(&root, "sid", false, SystemTime::now(), None);
        for index in 0..SESSION_FILE_LIMIT {
            match store.save_bash(StreamKind::Stdout, "ok\n") {
                SpillSave::Saved(_) => {}
                other => panic!("file {index}: {other:?}"),
            }
        }
        let bash_dir = store.bash_dir().unwrap();
        let count = fs::read_dir(&bash_dir).unwrap().count();
        assert_eq!(count, SESSION_FILE_LIMIT);
        let skipped = store.save_bash(StreamKind::Stdout, "over\n");
        assert_eq!(skipped, SpillSave::Skipped(SpillSkipReason::SpillLimit));
        assert_eq!(fs::read_dir(&bash_dir).unwrap().count(), SESSION_FILE_LIMIT);
    }

    #[test]
    fn spill_limit_counts_64_mib_and_kev_blobs_in_the_session_total() {
        let temp = unit_root();
        let root = temp.path().join("root");
        let events = temp.path().join("events.jsonl");
        let store =
            SpillStore::with_root(&root, "sid", false, SystemTime::now(), Some(events.clone()));
        let chunk = "a".repeat(FILE_LIMIT_BYTES);
        for index in 0..15 {
            match store.save_bash(StreamKind::Stdout, &chunk) {
                SpillSave::Saved(_) => {}
                other => panic!("chunk {index}: {other:?}"),
            }
        }
        let blob = store
            .save_kev_blob("blob_01", &chunk)
            .expect("kev blob within total");
        assert!(blob.starts_with(store.kev_dir().unwrap()));
        assert_eq!(fs::read_to_string(&blob).unwrap().len(), FILE_LIMIT_BYTES);
        assert_eq!(
            store.save_bash(StreamKind::Stdout, "one more\n"),
            SpillSave::Skipped(SpillSkipReason::SpillLimit)
        );
        assert_eq!(store.save_kev_blob("blob_02", "x"), None);
        let events = event_lines(&events);
        assert!(
            events
                .iter()
                .any(|event| event["event"] == "bash_output_spill_skipped"
                    && event["reason"] == "spill_limit")
        );
    }

    #[test]
    fn kev_blob_over_four_mib_is_not_saved() {
        let temp = unit_root();
        let root = temp.path().join("root");
        let events = temp.path().join("events.jsonl");
        let store =
            SpillStore::with_root(&root, "sid", false, SystemTime::now(), Some(events.clone()));
        let big = "x".repeat(FILE_LIMIT_BYTES + 1);
        assert_eq!(store.save_kev_blob("blob_01", &big), None);
        assert_eq!(fs::read_dir(store.kev_dir().unwrap()).unwrap().count(), 0);
        let events = event_lines(&events);
        assert!(
            events
                .iter()
                .any(|event| event["event"] == "bash_output_spill_skipped"
                    && event["reason"] == "spill_limit")
        );
    }

    #[test]
    fn kev_blob_numbering_advances_past_existing_files() {
        let temp = unit_root();
        let root = temp.path().join("root");
        let store = SpillStore::with_root(&root, "sid", false, SystemTime::now(), None);
        let kev_dir = store.kev_dir().unwrap();
        fs::write(kev_dir.join("blob_01.log"), "existing").unwrap();
        let first = store.save_kev_blob("blob_01", "fresh\n").unwrap();
        assert_eq!(
            first.file_name().and_then(|name| name.to_str()),
            Some("blob_02.log")
        );
        assert_eq!(
            fs::read_to_string(kev_dir.join("blob_01.log")).unwrap(),
            "existing"
        );
        assert_eq!(fs::read_to_string(&first).unwrap(), "fresh\n");
        let second = store.save_kev_blob("blob_02", "next\n").unwrap();
        assert_eq!(
            second.file_name().and_then(|name| name.to_str()),
            Some("blob_03.log")
        );
    }

    #[test]
    fn root_trailing_slash_or_dot_is_ruled_out_for_symlink_roots() {
        let temp = unit_root();
        let now = SystemTime::now();
        let target = temp.path().join("target");
        make_dir(&target, 0o700);
        let link = temp.path().join("root-link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        for suffix in ["/", "/."] {
            let root = PathBuf::from(format!("{}{}", link.display(), suffix));
            let store = SpillStore::with_root(&root, "sid", false, now, None);
            assert_eq!(
                store.save_bash(StreamKind::Stdout, "x"),
                SpillSave::Skipped(SpillSkipReason::UnsafeDir),
                "suffix {suffix}"
            );
            assert!(store.bash_dir().is_none(), "suffix {suffix}");
            drop(store);
            assert_eq!(fs::read_dir(&target).unwrap().count(), 0, "suffix {suffix}");
            assert!(
                fs::symlink_metadata(&link)
                    .unwrap()
                    .file_type()
                    .is_symlink(),
                "suffix {suffix}"
            );
        }
        let real = temp.path().join("real");
        make_dir(&real, 0o700);
        let dotdot = PathBuf::from(format!("{}/..", real.display()));
        let store = SpillStore::with_root(&dotdot, "sid", false, now, None);
        assert_eq!(
            store.save_bash(StreamKind::Stdout, "x"),
            SpillSave::Skipped(SpillSkipReason::UnsafeDir)
        );
        assert!(store.bash_dir().is_none());
        drop(store);
        assert!(!temp.path().join("s").exists());
    }

    #[test]
    fn kev_blob_rejects_invalid_ids_without_saving() {
        let temp = unit_root();
        let root = temp.path().join("root");
        let events = temp.path().join("events.jsonl");
        let store =
            SpillStore::with_root(&root, "sid", false, SystemTime::now(), Some(events.clone()));
        for blob_id in ["", "a/b", "a..b", "a\0b"] {
            assert_eq!(store.save_kev_blob(blob_id, "data"), None, "{blob_id:?}");
        }
        let kev_dir = store.kev_dir().unwrap();
        assert_eq!(fs::read_dir(&kev_dir).unwrap().count(), 0);
        let events = event_lines(&events);
        assert_eq!(
            events
                .iter()
                .filter(|event| event["event"] == "bash_output_spill_skipped"
                    && event["reason"] == "io_error")
                .count(),
            4,
            "{events:?}"
        );
        let saved = store.save_kev_blob("blob_01", "data").unwrap();
        assert_eq!(fs::read_to_string(&saved).unwrap(), "data");
    }

    #[test]
    fn unsafe_dirs_report_unsafe_dir_and_delete_nothing() {
        let temp = unit_root();
        let now = SystemTime::now();

        let root_wide = temp.path().join("root-wide");
        make_dir(&root_wide, 0o640);
        let store = SpillStore::with_root(&root_wide, "sid", false, now, None);
        assert!(store.bash_dir().is_none());
        assert!(store.allowed_read_dirs().is_empty());
        assert_eq!(
            store.save_bash(StreamKind::Stdout, "x"),
            SpillSave::Skipped(SpillSkipReason::UnsafeDir)
        );
        drop(store);
        assert!(root_wide.exists());
        assert_eq!(mode_of(&root_wide), 0o640);

        let target = temp.path().join("target");
        make_dir(&target, 0o700);
        let link = temp.path().join("root-link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let store = SpillStore::with_root(&link, "sid", false, now, None);
        assert_eq!(
            store.save_bash(StreamKind::Stdout, "x"),
            SpillSave::Skipped(SpillSkipReason::UnsafeDir)
        );
        drop(store);
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_dir(&target).unwrap().count(), 0);

        let root = temp.path().join("root-s-link");
        make_dir(&root, 0o700);
        let s_target = temp.path().join("s-target");
        make_dir(&s_target, 0o700);
        std::os::unix::fs::symlink(&s_target, root.join("s")).unwrap();
        let store = SpillStore::with_root(&root, "sid", false, now, None);
        assert_eq!(
            store.save_bash(StreamKind::Stdout, "x"),
            SpillSave::Skipped(SpillSkipReason::UnsafeDir)
        );
        drop(store);
        assert_eq!(fs::read_dir(&s_target).unwrap().count(), 0);
        assert!(
            fs::symlink_metadata(root.join("s"))
                .unwrap()
                .file_type()
                .is_symlink()
        );

        let root = temp.path().join("root-session-link");
        make_dir(&root, 0o700);
        make_dir(&root.join("s"), 0o700);
        let session_target = temp.path().join("session-target");
        make_dir(&session_target, 0o700);
        std::os::unix::fs::symlink(&session_target, root.join("s/fixed-0123abcd")).unwrap();
        let store =
            SpillStore::with_fixed_session_name(&root, "sid", "fixed-0123abcd", false, now, None);
        assert_eq!(
            store.save_bash(StreamKind::Stdout, "x"),
            SpillSave::Skipped(SpillSkipReason::UnsafeDir)
        );
        drop(store);
        assert_eq!(fs::read_dir(&session_target).unwrap().count(), 0);
        assert!(
            fs::symlink_metadata(root.join("s/fixed-0123abcd"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[test]
    fn wide_modes_on_s_sessions_and_subdirs_report_unsafe_dir() {
        let temp = unit_root();
        let now = SystemTime::now();

        let root = temp.path().join("root-wide-s");
        make_dir(&root, 0o700);
        make_dir(&root.join("s"), 0o660);
        let store = SpillStore::with_root(&root, "sid", false, now, None);
        assert_eq!(
            store.save_bash(StreamKind::Stdout, "x"),
            SpillSave::Skipped(SpillSkipReason::UnsafeDir)
        );
        drop(store);
        assert!(root.join("s").exists());

        let root = temp.path().join("root-wide-session");
        make_dir(&root, 0o700);
        make_dir(&root.join("s"), 0o700);
        make_dir(&root.join("s/fixed-11111111"), 0o640);
        let store =
            SpillStore::with_fixed_session_name(&root, "sid", "fixed-11111111", false, now, None);
        assert_eq!(
            store.save_bash(StreamKind::Stdout, "x"),
            SpillSave::Skipped(SpillSkipReason::UnsafeDir)
        );
        drop(store);
        assert!(root.join("s/fixed-11111111").exists());

        let root = temp.path().join("root-wide-bash");
        make_dir(&root, 0o700);
        make_dir(&root.join("s"), 0o700);
        let session = root.join("s/fixed-22222222");
        make_dir(&session, 0o700);
        make_dir(&session.join("bash"), 0o660);
        let store =
            SpillStore::with_fixed_session_name(&root, "sid", "fixed-22222222", false, now, None);
        assert_eq!(
            store.save_bash(StreamKind::Stdout, "x"),
            SpillSave::Skipped(SpillSkipReason::UnsafeDir)
        );
        drop(store);
        assert!(!session.join("bash/001-stdout.log").exists());
    }

    #[test]
    fn drop_cleans_session_dirs_unless_keep_spill_is_set() {
        let temp = unit_root();
        let root = temp.path().join("root");
        let store = SpillStore::with_root(&root, "sid", false, SystemTime::now(), None);
        let SpillSave::Saved(saved) = store.save_bash(StreamKind::Stdout, "data\n") else {
            panic!("save");
        };
        let session = store.session_dir().unwrap();
        assert!(saved.path.is_file());
        drop(store);
        assert!(!saved.path.exists());
        assert!(!session.exists());
        assert!(root.join("s").is_dir());

        let keep_root = temp.path().join("keep-root");
        let store = SpillStore::with_root(&keep_root, "sid", true, SystemTime::now(), None);
        let SpillSave::Saved(saved) = store.save_bash(StreamKind::Stdout, "keep\n") else {
            panic!("save");
        };
        let session = store.session_dir().unwrap();
        drop(store);
        assert!(saved.path.is_file());
        assert!(session.is_dir());
    }

    #[test]
    fn drop_cleanup_unsafe_leaves_unexpected_entries_and_emits_event() {
        let temp = unit_root();
        let root = temp.path().join("root");
        let events = temp.path().join("events.jsonl");
        let store =
            SpillStore::with_root(&root, "sid", false, SystemTime::now(), Some(events.clone()));
        let SpillSave::Saved(saved) = store.save_bash(StreamKind::Stdout, "data\n") else {
            panic!("save");
        };
        let bash_dir = store.bash_dir().unwrap();
        fs::create_dir(bash_dir.join("unexpected")).unwrap();
        let session = store.session_dir().unwrap();
        drop(store);
        assert!(saved.path.is_file());
        assert!(bash_dir.join("unexpected").is_dir());
        assert!(session.is_dir());
        let events = event_lines(&events);
        assert!(events.iter().any(|event| {
            event["event"] == "bash_output_spill_skipped" && event["reason"] == "cleanup_unsafe"
        }));
    }

    #[test]
    fn startup_cleanup_removes_only_old_matching_sessions() {
        let temp = unit_root();
        let root = temp.path().join("root");
        make_dir(&root, 0o700);
        make_dir(&root.join("s"), 0o700);
        let now = SystemTime::now();
        let old_time = now - Duration::from_secs(48 * 60 * 60);
        let recent_time = now - Duration::from_secs(60 * 60);

        let old = root.join("s/oldsess-0123abcd");
        make_dir(&old, 0o700);
        make_dir(&old.join("bash"), 0o700);
        make_dir(&old.join("kev"), 0o700);
        fs::write(old.join("bash/001-stdout.log"), "old\n").unwrap();
        fs::write(old.join("kev/blob_01.log"), "old\n").unwrap();
        for path in [&old, &old.join("bash"), &old.join("kev")] {
            set_mtime(path, old_time);
        }

        let recent = root.join("s/newsess-89abcdef");
        make_dir(&recent, 0o700);
        make_dir(&recent.join("bash"), 0o700);
        make_dir(&recent.join("kev"), 0o700);
        fs::write(recent.join("bash/001-stdout.log"), "recent\n").unwrap();
        for path in [&recent, &recent.join("bash"), &recent.join("kev")] {
            set_mtime(path, recent_time);
        }

        let bad_name = root.join("s/badsess-0123abc");
        make_dir(&bad_name, 0o700);
        make_dir(&bad_name.join("bash"), 0o700);
        make_dir(&bad_name.join("kev"), 0o700);
        for path in [&bad_name, &bad_name.join("bash"), &bad_name.join("kev")] {
            set_mtime(path, old_time);
        }

        let unexpected = root.join("s/extras-11223344");
        make_dir(&unexpected, 0o700);
        make_dir(&unexpected.join("bash"), 0o700);
        make_dir(&unexpected.join("kev"), 0o700);
        fs::write(unexpected.join("bash/keep.log"), "keep\n").unwrap();
        fs::create_dir(unexpected.join("bash/nested")).unwrap();
        for path in [
            &unexpected,
            &unexpected.join("bash"),
            &unexpected.join("kev"),
        ] {
            set_mtime(path, old_time);
        }

        let store = SpillStore::with_root(&root, "live", false, now, None);
        assert!(store.bash_dir().is_some());
        assert!(!old.exists(), "old session should be removed");
        assert!(recent.exists(), "recent session must remain");
        assert!(bad_name.exists(), "bad name must remain");
        assert!(unexpected.join("bash/keep.log").is_file());
        assert!(unexpected.join("bash/nested").is_dir());
        drop(store);
    }

    #[test]
    fn startup_cleanup_is_skipped_for_keep_spill_and_unsafe_root() {
        let temp = unit_root();
        let root = temp.path().join("keep-root");
        make_dir(&root, 0o700);
        make_dir(&root.join("s"), 0o700);
        let now = SystemTime::now();
        let old_time = now - Duration::from_secs(48 * 60 * 60);
        let old = root.join("s/oldsess-77778888");
        make_dir(&old, 0o700);
        make_dir(&old.join("bash"), 0o700);
        make_dir(&old.join("kev"), 0o700);
        for path in [&old, &old.join("bash"), &old.join("kev")] {
            set_mtime(path, old_time);
        }
        let store = SpillStore::with_root(&root, "live", true, now, None);
        assert!(store.bash_dir().is_some());
        assert!(old.exists(), "keep_spill also skips startup cleanup");
        drop(store);
        assert!(old.exists(), "keep_spill does not delete on drop");

        let target = temp.path().join("unsafe-target");
        make_dir(&target, 0o700);
        make_dir(&target.join("s"), 0o700);
        let stale = target.join("s/oldsess-55556666");
        make_dir(&stale, 0o700);
        make_dir(&stale.join("bash"), 0o700);
        make_dir(&stale.join("kev"), 0o700);
        for path in [&stale, &stale.join("bash"), &stale.join("kev")] {
            set_mtime(path, old_time);
        }
        let link = temp.path().join("root-link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let store = SpillStore::with_root(&link, "live", false, now, None);
        assert!(store.bash_dir().is_none());
        drop(store);
        assert!(stale.exists(), "an unsafe root must not trigger cleanup");
    }

    #[test]
    fn guidance_for_dropped_stream_avoids_full_and_original_size_claims() {
        let path = Path::new("/tmp/commandagent-1/s/sess/bash/001-stdout.log");
        let saved = saved_guidance_for_stream(path, 501, 4_000, 123);
        assert!(saved.starts_with("truncated output saved to "), "{saved}");
        assert!(!saved.contains("full"), "{saved}");
        assert!(!saved.contains("sed -n"), "{saved}");
        assert!(!saved.contains("tail -c"), "{saved}");
        assert!(saved.contains("use grep -n PATTERN "), "{saved}");

        let byte = byte_saved_guidance_for_stream(path, 8_001, 26_000, 123);
        assert!(byte.starts_with("truncated output saved to "), "{byte}");
        assert!(!byte.contains("full"), "{byte}");
        assert!(!byte.contains("sed -n"), "{byte}");
        assert!(!byte.contains("tail -c"), "{byte}");
        assert!(byte.contains("use grep -n -o PATTERN "), "{byte}");

        assert_eq!(
            not_saved_guidance_for_stream(SpillSkipReason::SpillLimit, 123),
            "truncated output not saved: spill_limit"
        );

        let with_size = truncated_file_guidance_for_stream(path, Some(9_437_184), Some(2_048), 123);
        assert!(
            with_size.starts_with(
                "truncated output (first 2 MiB and last 2 MiB of 9437184 bytes) saved to "
            ),
            "{with_size}"
        );
        assert!(!with_size.contains("full"), "{with_size}");
        assert!(
            with_size.contains("original lines 1-2048 keep their numbers"),
            "{with_size}"
        );
        let without_size = truncated_file_guidance_for_stream(path, None, None, 123);
        assert!(
            without_size.starts_with("truncated output (first 2 MiB and last 2 MiB) saved to "),
            "{without_size}"
        );
        assert!(!without_size.contains("original lines"), "{without_size}");
        assert_eq!(
            truncated_file_guidance(path, 5_000_000, 2_048),
            "truncated output (first 2 MiB and last 2 MiB of 5000000 bytes) saved to /tmp/commandagent-1/s/sess/bash/001-stdout.log; original lines 1-2048 keep their numbers, the gap is marked in the file; use grep -n PATTERN /tmp/commandagent-1/s/sess/bash/001-stdout.log"
        );
        assert_eq!(
            saved_guidance(path, 501, 4_000),
            "full output saved to /tmp/commandagent-1/s/sess/bash/001-stdout.log; read the omitted lines with sed -n '501,700p' /tmp/commandagent-1/s/sess/bash/001-stdout.log or grep -n PATTERN /tmp/commandagent-1/s/sess/bash/001-stdout.log (at most 200 lines per call)"
        );
        assert_eq!(
            byte_saved_guidance(path, 8_001, 26_000),
            "full output saved to /tmp/commandagent-1/s/sess/bash/001-stdout.log; read the omitted bytes with tail -c +8001 /tmp/commandagent-1/s/sess/bash/001-stdout.log | head -c 26000 or grep -n -o PATTERN /tmp/commandagent-1/s/sess/bash/001-stdout.log"
        );
    }

    #[test]
    fn dropped_spill_without_file_cut_is_refused_before_reserve_limit() {
        let temp = unit_root();
        let root = temp.path().join("root");
        let events = temp.path().join("events.jsonl");
        let store =
            SpillStore::with_root(&root, "sid", false, SystemTime::now(), Some(events.clone()));
        let content = "x".repeat(FILE_LIMIT_BYTES);

        let refused = store.save_bash_with_dropped(
            StreamKind::Stdout,
            &content,
            10,
            content.len() as u64 + 10,
            None,
        );
        assert_eq!(refused, SpillSave::Skipped(SpillSkipReason::SpillLimit));
        assert_eq!(fs::read_dir(store.bash_dir().unwrap()).unwrap().count(), 0);

        let next = store.save_bash(StreamKind::Stdout, "next\n");
        let SpillSave::Saved(saved) = next else {
            panic!("the refusal must not exhaust the session limit");
        };
        assert_eq!(saved.spill_index, 1);
        assert_eq!(saved.dropped_bytes, 0);
        assert_eq!(saved.captured_total_bytes, "next\n".len() as u64);
        assert_eq!(saved.original_head_lines, Some(1));

        let events = event_lines(&events);
        assert!(events.iter().any(|event| {
            event["event"] == "bash_output_spill_skipped" && event["reason"] == "spill_limit"
        }));
        assert!(
            events.iter().any(|event| {
                event["event"] == "bash_output_spilled" && event["spill_index"] == 1
            })
        );
    }

    #[test]
    fn dropped_spill_file_marks_dropped_bytes_without_original_line_claims() {
        let temp = unit_root();
        let root = temp.path().join("root");
        let store = SpillStore::with_root(&root, "sid", false, SystemTime::now(), None);
        let line = format!("{}\n", "y".repeat(1023));
        let mut content = String::with_capacity(line.len() * 4_200);
        for _ in 0..4_200 {
            content.push_str(&line);
        }
        assert!(content.len() > FILE_LIMIT_BYTES);
        let dropped = 1_048_576u64;
        let captured_total = 9_437_184u64;

        let save = store.save_bash_with_dropped(
            StreamKind::Stdout,
            &content,
            dropped,
            captured_total,
            Some(100),
        );
        let SpillSave::Saved(saved) = save else {
            panic!("expected saved spill");
        };
        assert!(saved.file_truncated);
        assert_eq!(saved.dropped_bytes, dropped);
        assert_eq!(saved.original_bytes, content.len());
        assert_eq!(saved.captured_total_bytes, captured_total);
        assert_eq!(saved.original_head_lines, Some(100));

        let saved_text = fs::read_to_string(&saved.path).unwrap();
        let marker_start = saved_text.find("[commandagent:").expect("marker");
        let marker_end = marker_start + saved_text[marker_start..].find('\n').unwrap();
        let marker = &saved_text[marker_start..marker_end];
        let head = &saved_text[..marker_start];
        let tail = &saved_text[marker_end + 1..];
        assert_eq!(
            marker,
            "[commandagent: spill file truncated: the middle was omitted; capture dropped 1048576 bytes]"
        );
        assert!(!marker.contains("original lines"), "{marker}");
        assert!(!marker.contains("full"), "{marker}");
        assert!(!marker.contains("kept first"), "{marker}");
        assert_eq!(head, &content[..head.len()]);
        assert_eq!(tail, &content[content.len() - tail.len()..]);
    }

    #[test]
    fn issue1473_history_save_limit_stops_at_192_without_exhausting_and_keeps_events() {
        let temp = unit_root();
        let root = temp.path().join("root");
        let events = temp.path().join("events.jsonl");
        let store =
            SpillStore::with_root(&root, "sid", false, SystemTime::now(), Some(events.clone()));
        for index in 0..HISTORY_FILE_LIMIT {
            let save = store.save_history_stream(StreamKind::Stdout, &format!("small-{index}\n"));
            let SpillSave::Saved(saved) = save else {
                panic!("history save {index}: {save:?}");
            };
            assert!(!saved.file_truncated);
            assert_eq!(mode_of(&saved.path), 0o600);
            assert!(saved.path.starts_with(store.bash_dir().unwrap()));
            assert_eq!(saved.spill_index, index as u64 + 1);
            assert_eq!(saved.original_bytes, format!("small-{index}\n").len());
            assert_eq!(saved.original_lines, 1);
        }
        assert_eq!(
            fs::read_dir(store.bash_dir().unwrap()).unwrap().count(),
            HISTORY_FILE_LIMIT
        );
        let over = store.save_history_stream(StreamKind::Stderr, "over\n");
        assert_eq!(over, SpillSave::Skipped(SpillSkipReason::SpillLimit));
        let big = "x".repeat(25_000);
        let SpillSave::Saved(saved_big) = store.save_bash(StreamKind::Stdout, &big) else {
            panic!("big stream must still be saved");
        };
        assert_eq!(saved_big.spill_index, HISTORY_FILE_LIMIT as u64 + 1);
        assert_eq!(saved_big.original_bytes, 25_000);
        let kev = store
            .save_kev_blob("blob_1473", "kev-data\n")
            .expect("kev blob must still be saved");
        assert!(kev.starts_with(store.kev_dir().unwrap()));
        assert_eq!(
            fs::read_dir(store.bash_dir().unwrap()).unwrap().count(),
            HISTORY_FILE_LIMIT + 1
        );
        let events = event_lines(&events);
        let spilled: Vec<_> = events
            .iter()
            .filter(|event| event["event"] == "bash_output_spilled")
            .collect();
        assert_eq!(spilled.len(), HISTORY_FILE_LIMIT + 1, "{events:?}");
        assert!(spilled.iter().any(|event| {
            event["spill_index"] == HISTORY_FILE_LIMIT as u64 + 1
                && event["bytes"] == 25_000
                && event["stream"] == "stdout"
        }));
        assert!(events.iter().any(|event| {
            event["event"] == "bash_output_spill_skipped" && event["reason"] == "spill_limit"
        }));
    }

    #[test]
    fn issue1483_file_payload_counts_partial_head_line_numbers() {
        let mut content = String::with_capacity(5_000_020);
        content.push_str("start\n");
        content.push_str(&"x".repeat(5_000_000));
        content.push_str("\nend");
        assert!(content.len() > FILE_LIMIT_BYTES);
        let (payload, truncated, head_lines) = file_payload(&content, 0);
        assert!(truncated);
        let parts = crate::util::head_tail_excerpt_parts(
            &content,
            FILE_LIMIT_BYTES,
            FILE_HEAD_BYTES,
            "spill file truncated",
        );
        let expected_head_lines = content[..parts.head_len]
            .bytes()
            .filter(|byte| *byte == b'\n')
            .count();
        assert_eq!(head_lines, expected_head_lines);
        assert_eq!(
            head_lines, 1,
            "the newline assembled for a mid-line head must not count as a line"
        );
        let tail_start = content.len() - parts.tail_len;
        let first = content.as_bytes()[..parts.head_len]
            .iter()
            .filter(|byte| **byte == b'\n')
            .count()
            + 1;
        let last = content.as_bytes()[..tail_start - 1]
            .iter()
            .filter(|byte| **byte == b'\n')
            .count()
            + 1;
        assert_eq!((first, last), (2, 2));
        let marker = format!(
            "[commandagent: spill file truncated: original lines {first}-{last} ({} bytes) not saved]",
            parts.omitted_bytes
        );
        assert!(payload.contains(&marker), "{marker}");
        let marker_line = payload
            .lines()
            .position(|line| {
                line.starts_with("[commandagent: spill file truncated: original lines ")
            })
            .map(|index| index + 1)
            .expect("marker line");
        let prefix = payload
            .split_once("[commandagent: spill file truncated")
            .expect("marker split")
            .0;
        assert_eq!(
            prefix
                .as_bytes()
                .iter()
                .filter(|byte| **byte == b'\n')
                .count()
                + 1,
            marker_line
        );
    }

    #[test]
    fn issue1483_fix1_truncated_file_guidance_omits_zero_head_lines_note() {
        let temp = unit_root();
        let store = SpillStore::with_root(
            &temp.path().join("root"),
            "sid-1483-zero",
            false,
            SystemTime::now(),
            None,
        );
        let content = "x".repeat(FILE_LIMIT_BYTES + 100_000);
        let SpillSave::Saved(saved) = store.save_bash(StreamKind::Stdout, &content) else {
            panic!("expected saved spill");
        };
        assert!(saved.file_truncated);
        assert_eq!(saved.saved_head_lines, 0);
        let guidance =
            truncated_file_guidance(&saved.path, saved.original_bytes, saved.saved_head_lines);
        assert!(!guidance.contains("original lines 1-"), "{guidance}");
        assert!(
            guidance.contains("the gap is marked in the file"),
            "{guidance}"
        );
    }
}
