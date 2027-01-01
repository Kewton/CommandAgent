//! Bounds on the text the lexical scan reads as commands (Issue #1674).
//!
//! A kept heredoc body is read by the scan calling itself, and the checks that
//! follow read the text the scan produces. Both grow with the command, so the
//! scan stops at these bounds and reports the text as unreadable: the callers
//! refuse it, as they do any text they cannot read to its end. A dropped data
//! body is not command text and is not counted.

/// The most heredoc bodies that may be read one inside another.
pub(super) const MAX_BODY_DEPTH: usize = 128;

/// The most bytes of kept bodies one scan reads, each counted every time it is
/// read as commands.
pub(super) const MAX_BODY_BYTES: usize = 128 * 1024;

/// The most bytes of one command outside its heredoc bodies.
pub(super) const MAX_COMMAND_BYTES: usize = 256 * 1024;

/// What is left of the bounds on bodies while one command is scanned.
pub(super) struct ReadBudget {
    depth: usize,
    body_bytes: usize,
}

impl ReadBudget {
    pub(super) fn new() -> Self {
        Self {
            depth: 0,
            body_bytes: MAX_BODY_BYTES,
        }
    }

    /// Whether the text being scanned is a kept body.
    pub(super) fn in_body(&self) -> bool {
        self.depth > 0
    }

    /// Charges a kept body of `len` bytes before it is read as commands, or
    /// `None` when it is one body too deep or too many bytes.
    pub(super) fn enter_body(&mut self, len: usize) -> Option<()> {
        if self.depth >= MAX_BODY_DEPTH {
            return None;
        }
        self.body_bytes = self.body_bytes.checked_sub(len)?;
        self.depth += 1;
        Some(())
    }

    pub(super) fn leave_body(&mut self) {
        self.depth -= 1;
    }
}
