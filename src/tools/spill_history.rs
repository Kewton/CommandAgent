//! Structured hand-off of a truncated Bash result from the tool layer to the
//! history layer (Issue #1416).

use std::ops::Range;

use crate::state::ConversationMessage;
use crate::tools::output_spill::{SpillSave, SpillStore, StreamKind};

#[derive(Debug, Clone)]
pub struct SpillStream {
    pub stream: StreamKind,
    pub stream_range: Range<usize>,
    pub head_range: Range<usize>,
    pub marker_range: Range<usize>,
    pub tail_range: Range<usize>,
    pub original_bytes: usize,
    pub original_lines: usize,
    pub byte_basis: bool,
    pub save: SpillSave,
    pub tail_starts_line: bool,
    pub dropped_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct UnsavedStream {
    pub stream: StreamKind,
    pub stream_range: Range<usize>,
}

#[derive(Debug, Clone)]
pub struct SpillDelivery {
    pub formatted: String,
    pub stdout_range: Range<usize>,
    pub stderr_range: Range<usize>,
    pub streams: Vec<SpillStream>,
    pub pending_streams: Vec<UnsavedStream>,
    pub dropped_streams: Vec<UnsavedStream>,
    pub reads_saved_output: bool,
}

fn single_occurrence(haystack: &str, needle: &str) -> Option<usize> {
    if needle.is_empty() {
        return None;
    }
    let start = haystack.find(needle)?;
    let rest = haystack.get(start + needle.len()..)?;
    (!rest.contains(needle)).then_some(start)
}

pub fn tool_message(
    spill: &SpillStore,
    name: &str,
    id: Option<String>,
    result: String,
) -> ConversationMessage {
    let delivery = spill.take_history_delivery();
    if name != "Bash" {
        return ConversationMessage::tool_result(name, id, result);
    }
    let Some(delivery) = delivery else {
        return ConversationMessage::tool_result(name, id, result);
    };
    let Some(formatted_start) = single_occurrence(&result, &delivery.formatted) else {
        return ConversationMessage::tool_result(name, id, result);
    };
    let bash_dir = spill.bash_dir();
    let mut save = |stream: StreamKind, content: &str| spill.save_history_stream(stream, content);
    let bounded = crate::state::tool_history::bash_history_content_with_delivery(
        &result,
        formatted_start,
        &delivery,
        &mut save,
        bash_dir.as_deref(),
    );
    ConversationMessage::tool_result(name, id, bounded)
}
