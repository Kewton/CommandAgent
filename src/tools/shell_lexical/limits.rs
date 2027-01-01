//! Bounds on the text the lexical scan reads as commands (Issue #1674).
//!
//! A kept heredoc body that a line closes is read by the scan calling itself,
//! and the checks that follow read the text the scan produces. Both grow with
//! the command, so the scan stops at these bounds and reports the text as
//! unreadable: the callers refuse it, as they do any text they cannot read to
//! its end. A dropped data body is not command text and is not counted.

/// The most heredoc bodies that may be read one inside another.
pub(super) const MAX_BODY_DEPTH: usize = 128;

/// The most bytes of kept bodies one scan reads, each counted every time the
/// scan calls itself on it. A body nothing closes is counted once, and not
/// again inside another body.
pub(super) const MAX_BODY_BYTES: usize = 128 * 1024;

/// The most bytes of one command outside its heredoc bodies.
pub(super) const MAX_COMMAND_BYTES: usize = 384 * 1024;

/// A body that nothing closes is read by the scan calling itself, once for each
/// such body, only while it is this shallow and these bytes last.
const MAX_REPEAT_DEPTH: usize = 32;
const MAX_REPEATED_BYTES: usize = 16 * 1024;

/// What is left of the bounds on bodies while one command is scanned.
pub(super) struct ReadBudget {
    depth: usize,
    body_bytes: usize,
    repeated_bytes: usize,
    exceeded: bool,
}

impl ReadBudget {
    pub(super) fn new() -> Self {
        Self {
            depth: 0,
            body_bytes: MAX_BODY_BYTES,
            repeated_bytes: MAX_REPEATED_BYTES,
            exceeded: false,
        }
    }

    /// Whether the text being scanned is a kept body.
    pub(super) fn in_body(&self) -> bool {
        self.depth > 0
    }

    /// Whether the scan stopped at one of the bounds.
    pub(super) fn exceeded(&self) -> bool {
        self.exceeded
    }

    /// Whether the scan may still call itself on `len` bytes that nothing
    /// closes.
    pub(super) fn take_repeat(&mut self, len: usize) -> bool {
        let left = self.repeated_bytes.checked_sub(len);
        match left {
            Some(left) if self.depth < MAX_REPEAT_DEPTH && len <= self.body_bytes => {
                self.repeated_bytes = left;
                true
            }
            _ => false,
        }
    }

    /// Records that the text cannot be read within the bounds.
    pub(super) fn exceed(&mut self) {
        self.exceeded = true;
    }

    /// Charges `len` bytes of a kept body, or `None` when they are too many.
    pub(super) fn charge(&mut self, len: usize) -> Option<()> {
        let left = self.body_bytes.checked_sub(len);
        self.exceeded |= left.is_none();
        self.body_bytes = left?;
        Some(())
    }

    /// Charges a kept body before the scan calls itself on it, or `None` when
    /// it is one body too deep or too many bytes.
    pub(super) fn enter_body(&mut self, len: usize) -> Option<()> {
        if self.depth >= MAX_BODY_DEPTH {
            self.exceeded = true;
            return None;
        }
        self.charge(len)?;
        self.depth += 1;
        Some(())
    }

    /// Whether `len` bytes of command outside any body are within the bound.
    pub(super) fn holds_command(&mut self, len: usize) -> bool {
        self.exceeded |= len > MAX_COMMAND_BYTES;
        len <= MAX_COMMAND_BYTES
    }

    pub(super) fn leave_body(&mut self) {
        self.depth -= 1;
    }
}
