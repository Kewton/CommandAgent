use std::collections::VecDeque;
use std::io::{self, Read};
use std::process::{Child, ChildStderr, ChildStdout, ExitStatus};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[cfg(test)]
use std::sync::atomic::AtomicUsize;

use super::{BoundedProcessOutcomeKind, BoundedProcessOutput};

const READ_CHUNK_BYTES: usize = 64 * 1024;
const POLL_TIMEOUT_MS: i32 = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamKind {
    Stdout,
    Stderr,
}

struct StreamBuffer {
    limit: usize,
    head_limit: usize,
    tail_limit: usize,
    head: Vec<u8>,
    tail: VecDeque<u8>,
    total: u64,
}

impl StreamBuffer {
    fn new(limit: usize) -> Self {
        let head_limit = limit / 2;
        let tail_limit = limit - head_limit;
        Self {
            limit,
            head_limit,
            tail_limit,
            head: Vec::new(),
            tail: VecDeque::new(),
            total: 0,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.total += bytes.len() as u64;
        let mut remaining = bytes;
        let head_room = self.head_limit.saturating_sub(self.head.len());
        if head_room > 0 {
            let take = head_room.min(remaining.len());
            self.head.extend_from_slice(&remaining[..take]);
            remaining = &remaining[take..];
        }
        if self.tail_limit > 0 && !remaining.is_empty() {
            self.tail.extend(remaining);
            let overflow = self.tail.len().saturating_sub(self.tail_limit);
            if overflow > 0 {
                self.tail.drain(..overflow);
            }
        }
    }

    fn finish(self) -> (Vec<u8>, u64) {
        if self.total <= self.limit as u64 {
            let mut out = Vec::with_capacity(self.head.len() + self.tail.len());
            out.extend_from_slice(&self.head);
            out.extend(self.tail);
            return (out, 0);
        }
        let dropped = self.total - self.limit as u64;
        let mut out = Vec::with_capacity(self.limit + 256);
        out.extend_from_slice(&self.head);
        if !out.is_empty() && !out.ends_with(b"\n") {
            out.push(b'\n');
        }
        let seam = format!(
            "[commandagent: {dropped} bytes dropped here; only the first {} and last {} bytes of the output are kept]",
            self.head_limit, self.tail_limit
        );
        out.extend_from_slice(seam.as_bytes());
        out.push(b'\n');
        out.extend(self.tail);
        if !out.is_empty() && !out.ends_with(b"\n") {
            out.push(b'\n');
        }
        let final_line = format!(
            "[commandagent: output exceeded {} bytes; {dropped} of {} bytes were dropped from the middle, so line and byte counts above exclude them]",
            self.limit, self.total
        );
        out.extend_from_slice(final_line.as_bytes());
        (out, dropped)
    }
}

struct CaptureState {
    stdout: StreamBuffer,
    stderr: StreamBuffer,
    stdout_finished: bool,
    stderr_finished: bool,
    stdout_failed: bool,
    stderr_failed: bool,
    progress: u64,
}

impl CaptureState {
    fn buffer_mut(&mut self, kind: StreamKind) -> &mut StreamBuffer {
        match kind {
            StreamKind::Stdout => &mut self.stdout,
            StreamKind::Stderr => &mut self.stderr,
        }
    }

    fn mark_finished(&mut self, kind: StreamKind, failed: bool) {
        match kind {
            StreamKind::Stdout => {
                self.stdout_finished = true;
                self.stdout_failed |= failed;
            }
            StreamKind::Stderr => {
                self.stderr_finished = true;
                self.stderr_failed |= failed;
            }
        }
        self.progress = self.progress.wrapping_add(1);
    }

    fn all_finished(&self) -> bool {
        self.stdout_finished && self.stderr_finished
    }

    fn failed(&self) -> bool {
        self.stdout_failed || self.stderr_failed
    }
}

struct CaptureShared {
    state: Mutex<CaptureState>,
    changed: Condvar,
    stdout_detach: AtomicBool,
    stderr_detach: AtomicBool,
}

pub(crate) struct Capture {
    shared: Arc<CaptureShared>,
    stdout_handle: Option<JoinHandle<()>>,
    stderr_handle: Option<JoinHandle<()>>,
}

impl Capture {
    pub(crate) fn new(limit: usize) -> Self {
        let shared = Arc::new(CaptureShared {
            state: Mutex::new(CaptureState {
                stdout: StreamBuffer::new(limit),
                stderr: StreamBuffer::new(limit),
                stdout_finished: false,
                stderr_finished: false,
                stdout_failed: false,
                stderr_failed: false,
                progress: 0,
            }),
            changed: Condvar::new(),
            stdout_detach: AtomicBool::new(false),
            stderr_detach: AtomicBool::new(false),
        });
        Self {
            shared,
            stdout_handle: None,
            stderr_handle: None,
        }
    }

    pub(crate) fn start(&mut self, child: &mut Child) -> io::Result<()> {
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        {
            let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            if stdout.is_none() {
                state.mark_finished(StreamKind::Stdout, false);
            }
            if stderr.is_none() {
                state.mark_finished(StreamKind::Stderr, false);
            }
        }
        if let Some(pipe) = stdout {
            self.stdout_handle =
                Some(self.spawn_reader(StreamKind::Stdout, StreamPipe::Stdout(pipe))?);
        }
        if let Some(pipe) = stderr {
            self.stderr_handle =
                Some(self.spawn_reader(StreamKind::Stderr, StreamPipe::Stderr(pipe))?);
        }
        Ok(())
    }

    fn spawn_reader(&self, kind: StreamKind, pipe: StreamPipe) -> io::Result<JoinHandle<()>> {
        #[cfg(test)]
        if fault_injection::should_fail_spawn() {
            return Err(io::Error::other("injected reader thread spawn failure"));
        }
        let context = ReaderContext {
            kind,
            #[cfg(test)]
            fault: fault_injection::take_read_fault(),
            #[cfg(test)]
            live_counter: fault_injection::current_live_counter(),
        };
        let shared = Arc::clone(&self.shared);
        thread::Builder::new().spawn(move || run_reader(pipe, shared, context))
    }

    pub(crate) fn all_finished(&self) -> bool {
        let state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        state.all_finished()
    }

    pub(crate) fn read_error(&self) -> Option<io::Error> {
        let state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .failed()
            .then(|| io::Error::other("process output reader failed"))
    }

    pub(crate) fn has_active_reader(&self) -> bool {
        let state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        !state.all_finished()
    }

    pub(crate) fn wait_for_progress(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        let start = state.progress;
        loop {
            if state.progress != start {
                return;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return;
            }
            let (guard, wait) = self
                .shared
                .changed
                .wait_timeout(state, remaining)
                .unwrap_or_else(|e| e.into_inner());
            state = guard;
            if state.progress != start || wait.timed_out() {
                return;
            }
        }
    }

    pub(crate) fn wait_until_finished(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if state.all_finished() {
                return true;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return state.all_finished();
            }
            let (guard, wait) = self
                .shared
                .changed
                .wait_timeout(state, remaining)
                .unwrap_or_else(|e| e.into_inner());
            state = guard;
            if wait.timed_out() {
                return state.all_finished();
            }
        }
    }

    pub(crate) fn join_finished(&mut self) {
        if let Some(handle) = self.stdout_handle.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.stderr_handle.take() {
            let _ = handle.join();
        }
    }

    pub(crate) fn detach_and_join(&mut self) {
        self.shared.stdout_detach.store(true, Ordering::SeqCst);
        self.shared.stderr_detach.store(true, Ordering::SeqCst);
        #[cfg(unix)]
        self.join_finished();
        #[cfg(not(unix))]
        {
            let _ = self.stdout_handle.take();
            let _ = self.stderr_handle.take();
        }
    }

    pub(crate) fn take_output(
        &mut self,
        kind: BoundedProcessOutcomeKind,
        status: Option<ExitStatus>,
        elapsed: Duration,
    ) -> BoundedProcessOutput {
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        let (stdout, stdout_dropped) =
            std::mem::replace(&mut state.stdout, StreamBuffer::new(0)).finish();
        let (stderr, stderr_dropped) =
            std::mem::replace(&mut state.stderr, StreamBuffer::new(0)).finish();
        BoundedProcessOutput {
            kind,
            status,
            stdout,
            stderr,
            elapsed,
            stdout_dropped_bytes: stdout_dropped,
            stderr_dropped_bytes: stderr_dropped,
        }
    }
}

struct FinishGuard {
    shared: Arc<CaptureShared>,
    kind: StreamKind,
    failed: bool,
}

impl FinishGuard {
    fn new(shared: Arc<CaptureShared>, kind: StreamKind) -> Self {
        Self {
            shared,
            kind,
            failed: false,
        }
    }

    fn mark_failed(&mut self) {
        self.failed = true;
    }
}

impl Drop for FinishGuard {
    fn drop(&mut self) {
        let failed = self.failed || thread::panicking();
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        state.mark_finished(self.kind, failed);
        self.shared.changed.notify_all();
    }
}

struct ReaderContext {
    kind: StreamKind,
    #[cfg(test)]
    fault: ReadFault,
    #[cfg(test)]
    live_counter: Option<Arc<AtomicUsize>>,
}

enum StreamPipe {
    Stdout(ChildStdout),
    Stderr(ChildStderr),
}

impl Read for StreamPipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            StreamPipe::Stdout(pipe) => pipe.read(buf),
            StreamPipe::Stderr(pipe) => pipe.read(buf),
        }
    }
}

#[cfg(unix)]
impl StreamPipe {
    fn raw_fd(&self) -> std::os::unix::io::RawFd {
        use std::os::unix::io::AsRawFd;
        match self {
            StreamPipe::Stdout(pipe) => pipe.as_raw_fd(),
            StreamPipe::Stderr(pipe) => pipe.as_raw_fd(),
        }
    }
}

fn is_detached(shared: &CaptureShared, kind: StreamKind) -> bool {
    match kind {
        StreamKind::Stdout => shared.stdout_detach.load(Ordering::Acquire),
        StreamKind::Stderr => shared.stderr_detach.load(Ordering::Acquire),
    }
}

#[cfg(test)]
struct LiveThreadGuard(Arc<AtomicUsize>);

#[cfg(test)]
impl Drop for LiveThreadGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn run_reader(mut pipe: StreamPipe, shared: Arc<CaptureShared>, context: ReaderContext) {
    #[cfg(test)]
    let _live = context.live_counter.clone().map(|counter| {
        counter.fetch_add(1, Ordering::SeqCst);
        LiveThreadGuard(counter)
    });
    let mut guard = FinishGuard::new(Arc::clone(&shared), context.kind);
    #[cfg(test)]
    if context.fault == ReadFault::Panic {
        panic!("injected reader thread panic");
    }
    #[cfg(test)]
    if context.fault == ReadFault::ReadError {
        guard.mark_failed();
        return;
    }
    let mut buffer = [0_u8; READ_CHUNK_BYTES];
    loop {
        if is_detached(&shared, context.kind) {
            break;
        }
        #[cfg(unix)]
        {
            let fd = pipe.raw_fd();
            let mut pollfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: `pollfd` is one initialized entry naming this thread's own
            // pipe descriptor; `poll` only writes `revents` in that entry.
            let ready = unsafe { libc::poll(&mut pollfd, 1, POLL_TIMEOUT_MS) };
            if ready < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                guard.mark_failed();
                return;
            }
            if ready == 0 {
                continue;
            }
            if pollfd.revents & libc::POLLNVAL != 0 {
                guard.mark_failed();
                return;
            }
            if pollfd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) == 0 {
                continue;
            }
            if is_detached(&shared, context.kind) {
                break;
            }
        }
        match pipe.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                state.buffer_mut(context.kind).push(&buffer[..read]);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => {
                guard.mark_failed();
                return;
            }
        }
    }
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadFault {
    None,
    ReadError,
    Panic,
}

#[cfg(test)]
pub(crate) mod fault_injection {
    use super::ReadFault;
    use std::cell::{Cell, RefCell};
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    thread_local! {
        static FAIL_SPAWN_AT: Cell<Option<usize>> = const { Cell::new(None) };
        static SPAWN_ATTEMPTS: Cell<usize> = const { Cell::new(0) };
        static READ_FAULT: Cell<ReadFault> = const { Cell::new(ReadFault::None) };
        static LIVE_COUNTER: RefCell<Option<Arc<AtomicUsize>>> = const { RefCell::new(None) };
    }

    pub(crate) fn reset() {
        FAIL_SPAWN_AT.with(|value| value.set(None));
        SPAWN_ATTEMPTS.with(|value| value.set(0));
        READ_FAULT.with(|value| value.set(ReadFault::None));
        LIVE_COUNTER.with(|value| *value.borrow_mut() = None);
    }

    pub(crate) fn fail_spawn_at(attempt: usize) {
        FAIL_SPAWN_AT.with(|value| value.set(Some(attempt)));
    }

    pub(crate) fn set_read_fault(fault: ReadFault) {
        READ_FAULT.with(|value| value.set(fault));
    }

    pub(crate) fn set_live_counter(counter: Arc<AtomicUsize>) {
        LIVE_COUNTER.with(|value| *value.borrow_mut() = Some(counter));
    }

    pub(super) fn should_fail_spawn() -> bool {
        let attempt = SPAWN_ATTEMPTS.with(|value| {
            let next = value.get() + 1;
            value.set(next);
            next
        });
        FAIL_SPAWN_AT.with(|value| value.get() == Some(attempt))
    }

    pub(super) fn take_read_fault() -> ReadFault {
        READ_FAULT.with(|value| value.get())
    }

    pub(super) fn current_live_counter() -> Option<Arc<AtomicUsize>> {
        LIVE_COUNTER.with(|value| value.borrow().clone())
    }
}
