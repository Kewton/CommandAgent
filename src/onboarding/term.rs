//! Hidden terminal input and signal handling for the setup wizard.
//!
//! Raw-mode input is scoped to one read: `ECHO`, `ECHONL`, `ISIG`, and
//! `ICANON` are cleared, and a drop guard always restores the original termios
//! and unregisters the self-pipe signal handlers. The signal pipes distinguish
//! SIGINT (130), SIGTERM (143), and SIGHUP (129); an EOF from a pipe or stdin
//! is treated as cancellation (130).

#![cfg(unix)]

use std::ffi::c_int;
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

use super::WizardExit;
use super::write_credentials::SecretInput;

pub(crate) enum HiddenOutcome {
    Line(SecretInput),
    TooLong,
    Unavailable,
}

pub(crate) enum PollResult {
    Ready(usize),
    Interrupted,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadResult {
    Bytes(usize),
    Eof,
    Retry,
    Failed,
}

pub(crate) trait TerminalOps {
    fn make_pipe(&mut self) -> Option<(OwnedFd, OwnedFd)>;
    fn register_signal(&mut self, signal: c_int, write: OwnedFd) -> Option<u64>;
    fn unregister(&mut self, token: u64) -> bool;
    fn tcgetattr(&mut self, fd: RawFd) -> Option<libc::termios>;
    fn tcsetattr(&mut self, fd: RawFd, mode: &libc::termios) -> bool;
    fn tcflush(&mut self, fd: RawFd, queue: c_int);
    fn poll(&mut self, fds: &mut [libc::pollfd], timeout_ms: c_int) -> PollResult;
    fn read(&mut self, fd: RawFd, buffer: &mut [u8]) -> ReadResult;
    fn write_prompt(&mut self, prompt: &str);
}

pub(crate) struct SystemOps {
    registered: Vec<(u64, signal_hook::SigId)>,
    next_token: u64,
}

impl SystemOps {
    pub(crate) fn new() -> Self {
        Self {
            registered: Vec::new(),
            next_token: 1,
        }
    }
}

impl TerminalOps for SystemOps {
    fn make_pipe(&mut self) -> Option<(OwnedFd, OwnedFd)> {
        let mut ends = [-1_i32; 2];
        // SAFETY: `ends` is writable for the two descriptors `pipe` fills in.
        if unsafe { libc::pipe(ends.as_mut_ptr()) } != 0 {
            return None;
        }
        let [read_fd, write_fd] = ends;
        // SAFETY: both descriptors were just returned by `pipe` and are owned here once.
        let read = unsafe { OwnedFd::from_raw_fd(read_fd) };
        // SAFETY: as above.
        let write = unsafe { OwnedFd::from_raw_fd(write_fd) };
        set_nonblocking_and_cloexec(read.as_raw_fd());
        set_nonblocking_and_cloexec(write.as_raw_fd());
        Some((read, write))
    }

    fn register_signal(&mut self, signal: c_int, write: OwnedFd) -> Option<u64> {
        match signal_hook::low_level::pipe::register(signal, write) {
            Ok(id) => {
                let token = self.next_token;
                self.next_token += 1;
                self.registered.push((token, id));
                Some(token)
            }
            Err(_) => None,
        }
    }

    fn unregister(&mut self, token: u64) -> bool {
        let Some(position) = self
            .registered
            .iter()
            .position(|(candidate, _)| *candidate == token)
        else {
            return false;
        };
        let (_, id) = self.registered.remove(position);
        signal_hook::low_level::unregister(id)
    }

    fn tcgetattr(&mut self, fd: RawFd) -> Option<libc::termios> {
        // SAFETY: an all-zero `termios` is a valid value for `tcgetattr` to fill in.
        let mut modes = unsafe { std::mem::zeroed::<libc::termios>() };
        // SAFETY: `fd` is open and `modes` is writable.
        if unsafe { libc::tcgetattr(fd, &raw mut modes) } == 0 {
            Some(modes)
        } else {
            None
        }
    }

    fn tcsetattr(&mut self, fd: RawFd, mode: &libc::termios) -> bool {
        const ATTEMPTS: usize = 8;
        for attempt in 0..ATTEMPTS {
            // SAFETY: `fd` is open and `mode` is a valid `termios` reference.
            if unsafe { libc::tcsetattr(fd, libc::TCSAFLUSH, mode) } == 0 {
                return true;
            }
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::Interrupted || attempt + 1 == ATTEMPTS {
                return false;
            }
        }
        false
    }

    fn tcflush(&mut self, fd: RawFd, queue: c_int) {
        // SAFETY: `fd` is open and `queue` is a valid flush selector.
        unsafe { libc::tcflush(fd, queue) };
    }

    fn poll(&mut self, fds: &mut [libc::pollfd], timeout_ms: c_int) -> PollResult {
        // SAFETY: `fds` is valid for the length passed and `poll` takes no other pointers.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };
        if ready > 0 {
            PollResult::Ready(ready as usize)
        } else if ready == 0 {
            PollResult::Ready(0)
        } else if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            PollResult::Interrupted
        } else {
            PollResult::Failed
        }
    }

    fn read(&mut self, fd: RawFd, buffer: &mut [u8]) -> ReadResult {
        // SAFETY: `fd` is open and `buffer` is writable for its length.
        let count = unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) };
        if count > 0 {
            return ReadResult::Bytes(count as usize);
        }
        if count == 0 {
            return ReadResult::Eof;
        }
        let error = std::io::Error::last_os_error();
        match error.kind() {
            std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock => ReadResult::Retry,
            _ => ReadResult::Failed,
        }
    }

    fn write_prompt(&mut self, prompt: &str) {
        print!("{prompt}");
        let _ = std::io::stdout().flush();
    }
}

fn set_nonblocking_and_cloexec(fd: RawFd) {
    // SAFETY: `fd` is open and `fcntl` takes no pointers.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL, 0) };
    if flags >= 0 {
        // SAFETY: as above.
        unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) };
    }
    // SAFETY: as above.
    let descriptor_flags = unsafe { libc::fcntl(fd, libc::F_GETFD, 0) };
    if descriptor_flags >= 0 {
        // SAFETY: as above.
        unsafe { libc::fcntl(fd, libc::F_SETFD, descriptor_flags | libc::FD_CLOEXEC) };
    }
}

struct SignalPipe {
    token: u64,
    read_fd: OwnedFd,
    code: i32,
}

struct HiddenReader<'a> {
    ops: &'a mut dyn TerminalOps,
    fd: RawFd,
    orig: libc::termios,
    pipes: Vec<SignalPipe>,
}

impl Drop for HiddenReader<'_> {
    fn drop(&mut self) {
        self.ops.tcsetattr(self.fd, &self.orig);
        for pipe in self.pipes.drain(..) {
            self.ops.unregister(pipe.token);
            drop(pipe.read_fd);
        }
    }
}

enum EscapeResult {
    Consumed,
    Byte(u8),
}

fn cleanup_signals(ops: &mut dyn TerminalOps, pipes: &mut Vec<SignalPipe>) {
    for pipe in pipes.drain(..) {
        ops.unregister(pipe.token);
        drop(pipe.read_fd);
    }
}

#[allow(
    clippy::unnecessary_cast,
    reason = "termios cc index types differ across unix targets"
)]
pub(crate) fn read_hidden_line(
    ops: &mut dyn TerminalOps,
    fd: RawFd,
    prompt: &str,
) -> Result<HiddenOutcome, WizardExit> {
    let Some(orig) = ops.tcgetattr(fd) else {
        return Ok(HiddenOutcome::Unavailable);
    };
    let mut pipes = Vec::new();
    for (signal, code) in [
        (libc::SIGINT, 130_i32),
        (libc::SIGTERM, 143_i32),
        (libc::SIGHUP, 129_i32),
    ] {
        let Some((read_fd, write_fd)) = ops.make_pipe() else {
            cleanup_signals(ops, &mut pipes);
            return Ok(HiddenOutcome::Unavailable);
        };
        match ops.register_signal(signal, write_fd) {
            Some(token) => pipes.push(SignalPipe {
                token,
                read_fd,
                code,
            }),
            None => {
                drop(read_fd);
                cleanup_signals(ops, &mut pipes);
                return Ok(HiddenOutcome::Unavailable);
            }
        }
    }
    let mut modes = orig;
    modes.c_lflag &= !(libc::ECHO | libc::ECHONL | libc::ISIG | libc::ICANON);
    modes.c_cc[libc::VMIN as usize] = 1;
    modes.c_cc[libc::VTIME as usize] = 0;
    if !ops.tcsetattr(fd, &modes) {
        cleanup_signals(ops, &mut pipes);
        return Ok(HiddenOutcome::Unavailable);
    }
    let mut reader = HiddenReader {
        ops,
        fd,
        orig,
        pipes,
    };
    reader.run(prompt)
}

impl HiddenReader<'_> {
    fn run(&mut self, prompt: &str) -> Result<HiddenOutcome, WizardExit> {
        self.ops.write_prompt(prompt);
        let mut input = SecretInput::new();
        'outer: loop {
            let mut fds = Vec::with_capacity(1 + self.pipes.len());
            fds.push(libc::pollfd {
                fd: self.fd,
                events: libc::POLLIN,
                revents: 0,
            });
            for pipe in &self.pipes {
                fds.push(libc::pollfd {
                    fd: pipe.read_fd.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                });
            }
            match self.ops.poll(&mut fds, -1) {
                PollResult::Interrupted => continue,
                PollResult::Failed => return Err(WizardExit { code: 130 }),
                PollResult::Ready(0) => continue,
                PollResult::Ready(_) => {}
            }
            for index in 0..self.pipes.len() {
                let revents = fds[index + 1].revents;
                if revents & libc::POLLNVAL != 0 {
                    return Err(WizardExit { code: 130 });
                }
                if revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) == 0 {
                    continue;
                }
                let mut byte = [0_u8; 1];
                match self
                    .ops
                    .read(self.pipes[index].read_fd.as_raw_fd(), &mut byte)
                {
                    ReadResult::Bytes(_) => {
                        let code = self.pipes[index].code;
                        return Err(WizardExit { code });
                    }
                    ReadResult::Eof | ReadResult::Failed => return Err(WizardExit { code: 130 }),
                    ReadResult::Retry => continue 'outer,
                }
            }
            let stdin_revents = fds[0].revents;
            if stdin_revents & libc::POLLNVAL != 0 {
                return Err(WizardExit { code: 130 });
            }
            if stdin_revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) == 0 {
                continue;
            }
            let mut byte = [0_u8; 1];
            match self.ops.read(self.fd, &mut byte) {
                ReadResult::Bytes(count) if count > 0 => {}
                ReadResult::Bytes(_) | ReadResult::Retry => continue,
                ReadResult::Eof | ReadResult::Failed => return Err(WizardExit { code: 130 }),
            }
            let mut current = byte[0];
            loop {
                if current == 0x1b {
                    match self.consume_escape()? {
                        EscapeResult::Consumed => break,
                        EscapeResult::Byte(next) => {
                            current = next;
                            continue;
                        }
                    }
                }
                match current {
                    b'\r' | b'\n' => return Ok(HiddenOutcome::Line(input)),
                    0x03 | 0x04 => return Err(WizardExit { code: 130 }),
                    0x7f | 0x08 => input.pop(),
                    0x00..=0x1f => {}
                    _ => {
                        if !input.push(current) {
                            self.ops.tcflush(self.fd, libc::TCIFLUSH);
                            return Ok(HiddenOutcome::TooLong);
                        }
                    }
                }
                break;
            }
        }
    }

    fn read_byte_with_timeout(&mut self, timeout_ms: c_int) -> Result<Option<u8>, WizardExit> {
        let mut fds = [libc::pollfd {
            fd: self.fd,
            events: libc::POLLIN,
            revents: 0,
        }];
        match self.ops.poll(&mut fds, timeout_ms) {
            PollResult::Interrupted => return Ok(None),
            PollResult::Failed => return Err(WizardExit { code: 130 }),
            PollResult::Ready(0) => return Ok(None),
            PollResult::Ready(_) => {}
        }
        let revents = fds[0].revents;
        if revents & libc::POLLNVAL != 0 {
            return Err(WizardExit { code: 130 });
        }
        if revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) == 0 {
            return Ok(None);
        }
        let mut byte = [0_u8; 1];
        match self.ops.read(self.fd, &mut byte) {
            ReadResult::Bytes(count) if count > 0 => Ok(Some(byte[0])),
            ReadResult::Bytes(_) | ReadResult::Retry => Ok(None),
            ReadResult::Eof | ReadResult::Failed => Err(WizardExit { code: 130 }),
        }
    }

    fn consume_escape(&mut self) -> Result<EscapeResult, WizardExit> {
        let Some(next) = self.read_byte_with_timeout(50)? else {
            return Ok(EscapeResult::Consumed);
        };
        match next {
            b'[' => {
                loop {
                    match self.read_byte_with_timeout(50)? {
                        Some(byte) if (0x40..=0x7e).contains(&byte) => break,
                        Some(_) => {}
                        None => break,
                    }
                }
                Ok(EscapeResult::Consumed)
            }
            b'O' => {
                let _ = self.read_byte_with_timeout(50)?;
                Ok(EscapeResult::Consumed)
            }
            other => Ok(EscapeResult::Byte(other)),
        }
    }
}
