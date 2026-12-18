//! Issue #1079: the report catalog scope used while a report is rendered, and
//! the fixed pieces of a report masked as a whole.

// While a report is rendered, the report catalog (the registered values and
// their pieces) is installed here, so a value cut to a length limit is masked
// with it first. Outside a report the run's catalog is used.
thread_local! {
    static REPORT_SCOPE: std::cell::RefCell<Option<crate::sensitive_data::RedactionContext>> =
        const { std::cell::RefCell::new(None) };
}

pub(crate) struct ReportScope {
    previous: Option<crate::sensitive_data::RedactionContext>,
}

impl ReportScope {
    pub(crate) fn enter(context: Option<crate::sensitive_data::RedactionContext>) -> Self {
        let previous = REPORT_SCOPE.with(|scope| {
            let mut scope = scope.borrow_mut();
            let previous = scope.clone();
            if context.is_some() {
                *scope = context;
            }
            previous
        });
        Self { previous }
    }

    /// Enter `context` only when no report scope is active, so a caller's
    /// path scope is not replaced by the thread's current one.
    pub(crate) fn enter_if_absent(
        context: impl FnOnce() -> Option<crate::sensitive_data::RedactionContext>,
    ) -> Self {
        let active = REPORT_SCOPE.with(|scope| scope.borrow().is_some());
        Self::enter(if active { None } else { context() })
    }
}

impl Drop for ReportScope {
    fn drop(&mut self) {
        let previous = self.previous.take();
        REPORT_SCOPE.with(|scope| *scope.borrow_mut() = previous);
    }
}

pub(super) fn current_report_context() -> Option<crate::sensitive_data::RedactionContext> {
    REPORT_SCOPE.with(|scope| scope.borrow().clone())
}

pub(crate) fn active_report_context(
    events_path: Option<&std::path::Path>,
    workspace_root: Option<&std::path::Path>,
) -> Option<crate::sensitive_data::RedactionContext> {
    crate::sensitive_data::registered_for(events_path)
        .or_else(|| crate::sensitive_data::registered_for(workspace_root))
        .map(|context| crate::sensitive_data::report_context(&context))
        .or_else(current_report_context)
        .or_else(|| {
            crate::sensitive_data::current()
                .map(|context| crate::sensitive_data::report_context(&context))
        })
}

pub(crate) fn scrub_report_text(
    text: &str,
    events_path: Option<&std::path::Path>,
    workspace_root: Option<&std::path::Path>,
) -> String {
    active_report_context(events_path, workspace_root)
        .map(|context| context.scrub_text(text))
        .unwrap_or_else(|| text.to_string())
}

pub(super) fn scrub_for_snippet(body: &str) -> String {
    REPORT_SCOPE
        .with(|scope| {
            scope
                .borrow()
                .as_ref()
                .map(|context| context.scrub_text(body))
        })
        .unwrap_or_else(|| crate::sensitive_data::scrub_active(body))
}

/// Issue #1079 rule 4: the fixed pieces that stay in a report masked as a
/// whole, for every language.
pub(crate) fn masked_report_pieces() -> &'static [String] {
    static PIECES: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    PIECES.get_or_init(|| {
        let mut pieces = super::human_summary::masked_pieces();
        pieces.extend(masked_gate_pieces());
        pieces.retain(|piece| !piece.trim().is_empty());
        pieces.sort();
        pieces.dedup();
        pieces
    })
}

/// The Gate 3/Gate 4 transcript entry and display masked as a whole: the
/// heading and the `Sheet path:` label stay; everything else is the marker.
pub fn masked_gate_transcript(full: bool, marker: &str) -> String {
    format!("# {}\n\n{marker}\n\nSheet path: {marker}", gate_title(full))
}

pub fn masked_gate_display(full: bool, marker: &str) -> String {
    format!("# {}\n\n{marker}", gate_title(full))
}

fn gate_title(full: bool) -> &'static str {
    if full {
        "Gate 3 — Acceptance"
    } else {
        "Gate 4 — Failure and next action"
    }
}

fn masked_gate_pieces() -> Vec<String> {
    const CUT: &str = "\u{0}";
    let mut pieces = Vec::new();
    for full in [true, false] {
        let gate = if full { "Gate 3" } else { "Gate 4" };
        // As `transcript::append` writes it, one entry after another.
        let entry = format!(
            "{CUT}\n\n\n## {gate}\n\n{}\n\n{CUT}",
            masked_gate_transcript(full, CUT)
        );
        pieces.extend(entry.split(CUT).map(str::to_string));
        pieces.extend(
            masked_gate_display(full, CUT)
                .split(CUT)
                .map(str::to_string),
        );
    }
    pieces
}
