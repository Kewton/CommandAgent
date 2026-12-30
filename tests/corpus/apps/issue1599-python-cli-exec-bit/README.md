# issue1599-python-cli-exec-bit

Executable-bit repair cases for python-cli from Issue #1599.

Rules:

- Intermediate phase order is deterministic -> model -> deterministic: the
  profile's deterministic repair runs before the model repair, and once more
  after it when the repair preserves file contents.
- Final acceptance runs one content-preserving pass after each model repair.
- A content-preserving profile gets no `manifest_repair` grant and no
  dependency reinstall for a mode-only change.
- Symlink, missing, unreadable, directory and broken-syntax entrypoints are
  not repaired; the existing invariant still fails them.
- Repair never follows a symlink, including a symlinked parent directory.
