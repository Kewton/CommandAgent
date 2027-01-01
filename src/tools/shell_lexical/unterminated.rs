//! A kept heredoc body that no line closes (Issue #1674).
//!
//! Such a body is the whole rest of the text. Past a small amount the scan
//! reads it where it is, with the state it already has, instead of calling
//! itself on it: a heredoc the rest opens and does not close is then read on
//! the same way, so neither the depth nor the text grows with the number of
//! them. What the scan asks of each such rest is answered here from one pass
//! over the text.

use std::collections::HashMap;
use std::path::Path;

use super::{Heredoc, flatten_quotes};

/// The most lines repeated for the bodies that are not read on their own, more
/// than the folders the write guard follows, and the most bytes of them.
const MAX_REPEATED_LINES: usize = 256;
const MAX_REPEATED_LINE_BYTES: usize = 128 * 1024;

/// The answers for the rest of one text from any position in it.
pub(super) struct RestIndex<'a> {
    /// The start of the last line with each content, as written.
    lines: HashMap<&'a [u8], usize>,
    /// The same, with the leading tabs of each line removed.
    untabbed: HashMap<&'a [u8], usize>,
    /// The start of the last line that ends with a backslash.
    last_continued: Option<usize>,
    /// The last backtick or `$(`.
    last_execution: Option<usize>,
    /// Whether the quotes of the text from each position are balanced.
    balanced: Vec<bool>,
}

impl<'a> RestIndex<'a> {
    pub(super) fn new(bytes: &'a [u8]) -> Self {
        let mut lines = HashMap::new();
        let mut untabbed = HashMap::new();
        let mut last_continued = None;
        let mut start = 0usize;
        for line in bytes.split(|byte| *byte == b'\n') {
            lines.insert(line, start);
            untabbed.insert(super::strip_leading_tabs(line), start);
            if line.ends_with(b"\\") {
                last_continued = Some(start);
            }
            start += line.len() + 1;
        }
        let last_execution = (0..bytes.len()).rev().find(|&at| {
            bytes[at] == b'`' || (bytes[at] == b'$' && bytes.get(at + 1) == Some(&b'('))
        });
        Self {
            lines,
            untabbed,
            last_continued,
            last_execution,
            balanced: balanced_suffixes(bytes),
        }
    }

    fn content(&self, heredoc: &Heredoc) -> &HashMap<&'a [u8], usize> {
        if heredoc.dash {
            &self.untabbed
        } else {
            &self.lines
        }
    }

    /// Whether a line from `start` on closes `heredoc`.
    pub(super) fn closes(&self, heredoc: &Heredoc, start: usize) -> bool {
        self.content(heredoc)
            .get(heredoc.delimiter.as_slice())
            .is_some_and(|&line| line >= start)
    }

    /// Whether the body from `start` to the end, which nothing closes, can be
    /// read as commands: the refusals of `locate_body`, and of a kept body.
    pub(super) fn readable(&self, heredoc: &Heredoc, start: usize) -> bool {
        let after = |found: Option<usize>| found.is_some_and(|at| at >= start);
        let mut with_return = heredoc.delimiter.clone();
        with_return.push(b'\r');
        let returned = after(self.content(heredoc).get(with_return.as_slice()).copied());
        let expands = !heredoc.quoted && (after(self.last_continued) || after(self.last_execution));
        !returned && !expands && self.balanced[start]
    }
}

/// Reading the rest once more for a body in it would show its folder changes
/// once more, and the folders the write guard follows add up with them. Append
/// those lines, for each body of `skipped` from the innermost out. `None` when
/// they are too long to repeat.
pub(super) fn repeat_folder_changes(
    bytes: &[u8],
    skipped: &[usize],
    out: &mut Vec<u8>,
) -> Option<()> {
    let Some(&first) = skipped.first() else {
        return Some(());
    };
    if !changes_folder(&flatten_quotes(&bytes[first..])) {
        return Some(());
    }
    let mut lines: Vec<(usize, Vec<u8>)> = Vec::new();
    let (mut start, mut at) = (first, first);
    for line in bytes[first..].split(|byte| *byte == b'\n') {
        at += line.len() + 1;
        // A continued line is one line with the next.
        if line.ends_with(b"\\") && at < bytes.len() {
            continue;
        }
        let flat = flatten_quotes(&bytes[start..bytes.len().min(at - 1)]);
        if changes_folder(&flat) {
            lines.push((start, flat));
        }
        start = at;
    }
    let repeated = skipped.iter().rev().flat_map(|&body| {
        let from = lines.partition_point(|(start, _)| *start < body);
        &lines[from..]
    });
    out.push(b'\n');
    let mut left = MAX_REPEATED_LINE_BYTES;
    for (_, line) in repeated.take(MAX_REPEATED_LINES) {
        left = left.checked_sub(line.len())?;
        out.extend_from_slice(line);
        out.push(b'\n');
    }
    Some(())
}

/// Whether the write guard's own reading of a flattened text finds a folder it
/// changes to.
fn changes_folder(flat: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(flat) else {
        return true;
    };
    // In the flattened text a `#` starts no comment, and this text is not read
    // for heredocs again.
    let text = text.replace('#', "_").replace("<<", "< ");
    crate::tools::bash_write_guard::inspect_working_directory(&text, Path::new(""))
        .has_working_directory()
}

/// For each position, whether [`super::body_is_readable`] holds of the text
/// from there. Found backwards in one pass, for the four states it can be in.
fn balanced_suffixes(bytes: &[u8]) -> Vec<bool> {
    const PLAIN: usize = 0;
    const SINGLE: usize = 1;
    const DOUBLE: usize = 2;
    const BACKTICK: usize = 3;
    // Past the end, only the plain state is balanced.
    let end = [true, false, false, false];
    let mut states = vec![end; bytes.len() + 2];
    for at in (0..bytes.len()).rev() {
        let (next, second) = (states[at + 1], states[at + 2]);
        let byte = bytes[at];
        let mut here = [false; 4];
        here[PLAIN] = match byte {
            b'\'' => next[SINGLE],
            b'"' => next[DOUBLE],
            b'`' => next[BACKTICK],
            b'\\' => second[PLAIN],
            _ => next[PLAIN],
        };
        here[SINGLE] = if byte == b'\'' {
            next[PLAIN]
        } else {
            next[SINGLE]
        };
        for (state, quote) in [(DOUBLE, b'"'), (BACKTICK, b'`')] {
            here[state] = match byte {
                b'\\' => second[state],
                _ if byte == quote => next[PLAIN],
                _ => next[state],
            };
        }
        states[at] = here;
    }
    states.into_iter().map(|state| state[PLAIN]).collect()
}

#[cfg(test)]
mod tests {
    use super::super::{body_contains_execution, body_is_readable, locate_body};
    use super::*;

    const ALPHABET: &[u8] = b"a\n\t\r\\'\"`$(";

    /// Every answer of the index is the one that reading the rest itself gives.
    #[test]
    fn the_answers_for_each_rest_are_those_of_reading_it() {
        for length in 1..=5u32 {
            for number in 0..ALPHABET.len().pow(length) {
                let text: Vec<u8> = (0..length)
                    .map(|place| ALPHABET[number / ALPHABET.len().pow(place) % ALPHABET.len()])
                    .collect();
                compare(&text);
            }
        }
    }

    fn compare(text: &[u8]) {
        let index = RestIndex::new(text);
        let starts = (0..text.len()).filter(|&at| at == 0 || text[at - 1] == b'\n');
        for start in starts {
            for (quoted, dash) in [(false, false), (false, true), (true, false), (true, true)] {
                let heredoc = Heredoc {
                    delimiter: b"a".to_vec(),
                    quoted,
                    dash,
                };
                let body = &text[start..];
                let found = locate_body(text, start, &heredoc);
                if index.closes(&heredoc, start) {
                    assert!(found.is_none_or(|(end, _)| end < text.len()), "{text:?}");
                    continue;
                }
                let read = found.is_some()
                    && (quoted || !body_contains_execution(body))
                    && body_is_readable(body);
                assert_eq!(
                    index.readable(&heredoc, start),
                    read,
                    "{text:?} {start} {quoted} {dash}"
                );
            }
        }
    }
}
