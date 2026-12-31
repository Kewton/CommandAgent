use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::Value;

pub(crate) const REPEATED_READ_HINT: &str = "This Read turn repeats a path and line range already read since the last Write, Edit, or Bash call. Finish with a final answer if all work is done, otherwise go on.";

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ReadKey {
    path: PathBuf,
    start_line: Option<usize>,
    end_line: Option<usize>,
}

#[derive(Debug, Clone)]
pub(crate) enum ReadSeriesEvent {
    Break,
    Read(ReadKey),
}

pub(crate) fn read_key(root: &Path, arguments: &Value) -> Option<ReadKey> {
    let raw = arguments.get("path")?.as_str()?;
    let path = if crate::tools::workspace_scope::is_container() {
        crate::tools::workspace_scope::paths::prepare_read(root, raw)
            .ok()?
            .resolved
    } else {
        let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let target = if Path::new(raw).is_absolute() {
            PathBuf::from(raw)
        } else {
            root.join(raw)
        };
        target.canonicalize().unwrap_or(target)
    };
    let start_line = arguments
        .get("start_line")
        .and_then(Value::as_u64)
        .map(|value| value as usize);
    let end_line = arguments
        .get("end_line")
        .and_then(Value::as_u64)
        .map(|value| value as usize);
    Some(ReadKey {
        path,
        start_line,
        end_line,
    })
}

#[derive(Debug, Default)]
pub(crate) struct PostWriteCompletionTracker {
    written_paths: BTreeSet<String>,
    unresolved_bash_failure: bool,
    unresolved_mutation_failure: bool,
    environment_failure_kind: Option<&'static str>,
    series_reads: BTreeSet<ReadKey>,
    series_hinted: bool,
}

impl PostWriteCompletionTracker {
    fn clear_series(&mut self) {
        self.series_reads.clear();
        self.series_hinted = false;
    }

    pub(crate) fn note_successful_write(&mut self, path: &str) {
        self.written_paths.insert(path.to_string());
        self.unresolved_bash_failure = false;
        self.unresolved_mutation_failure = false;
        self.environment_failure_kind = None;
        self.clear_series();
    }

    pub(crate) fn note_recoverable_tool_error(&mut self, tool_name: &str) {
        if matches!(tool_name, "Write" | "Edit" | "Bash") {
            self.clear_series();
        }
        if self.written_paths.is_empty() {
            return;
        }
        match tool_name {
            "Bash" => self.unresolved_bash_failure = true,
            "Write" | "Edit" => self.unresolved_mutation_failure = true,
            _ => {}
        }
    }

    pub(crate) fn note_bash_result(
        &mut self,
        succeeded: bool,
        environment_failure_kind: Option<&'static str>,
    ) {
        self.clear_series();
        if self.written_paths.is_empty() {
            return;
        }
        self.unresolved_bash_failure = !succeeded;
        self.environment_failure_kind = (!succeeded).then_some(environment_failure_kind).flatten();
    }

    pub(crate) fn environment_failure_reason(&self) -> Option<String> {
        self.environment_failure_kind.map(|kind| {
            format!("deterministic_environment_error:{kind}: command could not execute")
        })
    }

    pub(crate) fn observe_turn(
        &mut self,
        all_tools_are_reads: bool,
        events: &[ReadSeriesEvent],
        may_hint: bool,
    ) -> bool {
        let reads = events
            .iter()
            .filter_map(|event| match event {
                ReadSeriesEvent::Read(key) => Some(key),
                ReadSeriesEvent::Break => None,
            })
            .collect::<Vec<_>>();
        let all_already_read =
            !reads.is_empty() && reads.iter().all(|key| self.series_reads.contains(*key));
        for event in events {
            match event {
                ReadSeriesEvent::Break => self.clear_series(),
                ReadSeriesEvent::Read(key) => {
                    self.series_reads.insert(key.clone());
                }
            }
        }
        if may_hint && all_tools_are_reads && all_already_read && !self.series_hinted {
            self.series_hinted = true;
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(path: &str, start_line: Option<usize>, end_line: Option<usize>) -> ReadKey {
        ReadKey {
            path: PathBuf::from(path),
            start_line,
            end_line,
        }
    }

    fn read(path: &str, start_line: Option<usize>, end_line: Option<usize>) -> ReadSeriesEvent {
        ReadSeriesEvent::Read(key(path, start_line, end_line))
    }

    #[test]
    fn a_repeated_read_turn_gives_one_hint_per_series() {
        let mut tracker = PostWriteCompletionTracker::default();
        assert!(!tracker.observe_turn(true, &[read("notes.txt", Some(1), Some(2))], true));
        assert!(tracker.observe_turn(true, &[read("notes.txt", Some(1), Some(2))], true));
        assert!(!tracker.observe_turn(true, &[read("notes.txt", Some(1), Some(2))], true));
    }

    #[test]
    fn different_ranges_and_alternating_files_hint_only_once_both_are_in_the_series() {
        let mut tracker = PostWriteCompletionTracker::default();
        assert!(!tracker.observe_turn(true, &[read("notes.txt", Some(1), Some(2))], true));
        assert!(!tracker.observe_turn(true, &[read("notes.txt", Some(3), Some(4))], true));
        assert!(tracker.observe_turn(true, &[read("notes.txt", Some(1), Some(2))], true));
        assert!(!tracker.observe_turn(true, &[read("notes.txt", Some(3), Some(4))], true));

        let mut alternating = PostWriteCompletionTracker::default();
        assert!(!alternating.observe_turn(true, &[read("a.txt", None, None)], true));
        assert!(!alternating.observe_turn(true, &[read("b.txt", None, None)], true));
        assert!(alternating.observe_turn(true, &[read("a.txt", None, None)], true));
        assert!(!alternating.observe_turn(true, &[read("b.txt", None, None)], true));
    }

    #[test]
    fn a_break_starts_a_new_series_and_non_read_turns_do_not_hint() {
        let mut tracker = PostWriteCompletionTracker::default();
        assert!(!tracker.observe_turn(true, &[read("notes.txt", None, None)], true));
        assert!(!tracker.observe_turn(false, &[ReadSeriesEvent::Break], true));
        assert!(!tracker.observe_turn(true, &[read("notes.txt", None, None)], true));
        assert!(tracker.observe_turn(true, &[read("notes.txt", None, None)], true));

        let mut mixed = PostWriteCompletionTracker::default();
        assert!(!mixed.observe_turn(true, &[read("notes.txt", None, None)], true));
        assert!(!mixed.observe_turn(false, &[read("notes.txt", None, None)], true));
        assert!(mixed.observe_turn(true, &[read("notes.txt", None, None)], true));
    }

    #[test]
    fn a_suppressed_hint_is_not_used_up() {
        let mut tracker = PostWriteCompletionTracker::default();
        assert!(!tracker.observe_turn(true, &[read("notes.txt", None, None)], false));
        assert!(!tracker.observe_turn(true, &[read("notes.txt", None, None)], false));
        assert!(tracker.observe_turn(true, &[read("notes.txt", None, None)], true));
    }

    #[test]
    fn environment_failure_is_reported_only_after_a_write_and_cleared_by_a_result() {
        let mut tracker = PostWriteCompletionTracker::default();
        tracker.note_bash_result(false, Some("exit_127"));
        assert_eq!(tracker.environment_failure_reason(), None);

        tracker.note_successful_write("hello.py");
        tracker.note_bash_result(false, Some("exit_127"));
        assert_eq!(
            tracker.environment_failure_reason().as_deref(),
            Some("deterministic_environment_error:exit_127: command could not execute")
        );
        tracker.note_bash_result(true, None);
        assert_eq!(tracker.environment_failure_reason(), None);
    }
}
