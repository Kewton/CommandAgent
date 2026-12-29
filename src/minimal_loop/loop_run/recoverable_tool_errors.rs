use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::tools::registry::tool_error_kind;

/// Issue #1236: refusals of a path outside the workspace are counted for the whole
/// run, not just consecutively, because a model can reword the path to escape the
/// per-error streak. The refusal itself is unchanged; only the stop is bounded.
pub(super) const WORKSPACE_PATH_REJECTION_RUN_LIMIT: usize = 5;

#[derive(Debug, Default)]
pub(super) struct RecoverableToolErrorState {
    key: Option<String>,
    repeats: usize,
    // This state lives for one run_session, like the existing repeat limit.
    // Unrelated successes and different paths cannot erase unresolved misses.
    missing_reads: BTreeMap<PathBuf, usize>,
    // Issue #1236: cumulative, never reset by a success, so renaming the path
    // cannot extend the run's allowance to escape the workspace.
    workspace_path_rejections: usize,
    // Issue #1326: the per-run count of offline refusals. It is visibility only:
    // an offline refusal never stops the run, so nothing here is compared to a
    // limit. A success does not reset it, because the count is per run.
    offline_command_refusals: usize,
}

impl RecoverableToolErrorState {
    pub(super) fn record(&mut self, tool_name: &str, err: &anyhow::Error) -> usize {
        if let Some(missing) =
            crate::tools::workspace_scope::paths::container_missing_read_from_error(err)
        {
            let count = self.missing_reads.entry(missing.path.clone()).or_default();
            *count += 1;
            return *count;
        }
        if let Some(missing) = crate::tools::read_missing::from_error(err) {
            let count = self.missing_reads.entry(missing.path.clone()).or_default();
            *count += 1;
            return *count;
        }
        if crate::tools::placeholder_path::is_placeholder_rejection(tool_name, err) {
            return 0;
        }
        if self.is_recoverable_workspace_path_rejection(err) {
            // Counted for the whole run, so renaming the path cannot buy another
            // allowance, and the identical-message streak below still applies.
            self.workspace_path_rejections += 1;
        }
        let kind = tool_error_kind(err);
        let key = if let Some(access) = crate::tools::hidden_path::access_from_error(err) {
            format!("hidden_path:{}", access.path)
        } else if kind == "command_timeout" {
            format!(
                "{tool_name}:{kind}:{}",
                super::command_timeout_similarity_key(&err.to_string())
            )
        } else {
            format!("{tool_name}:{kind}:{err}")
        };
        if self.key.as_deref() == Some(key.as_str()) {
            self.repeats += 1;
        } else {
            self.key = Some(key);
            self.repeats = 1;
        }
        self.repeats
    }

    /// Issue #1236: whether this error is a workspace-escape refusal the loop may
    /// hand back to the model. The refusal still happened and nothing was written.
    pub(super) fn is_recoverable_workspace_path_rejection(&self, err: &anyhow::Error) -> bool {
        crate::tools::path_guard::recoverable_workspace_path_rejection(err)
    }

    /// Issue #1236: how many workspace-escape refusals this run has accumulated.
    #[cfg(test)]
    pub(super) fn workspace_path_rejections(&self) -> usize {
        self.workspace_path_rejections
    }

    /// Issue #1236: whether the run's cumulative escape allowance is used up. The
    /// declared count is the allowance, so the refusal after it ends the step.
    pub(super) fn workspace_path_rejection_limit_reached(&self) -> bool {
        self.workspace_path_rejections > WORKSPACE_PATH_REJECTION_RUN_LIMIT
    }

    /// Issue #1326: count one offline refusal for the run.
    pub(super) fn record_offline_command_refusal(&mut self) -> usize {
        self.offline_command_refusals += 1;
        self.offline_command_refusals
    }

    /// Issue #1326: how many offline refusals this run has accumulated.
    #[cfg(test)]
    pub(super) fn offline_command_refusals(&self) -> usize {
        self.offline_command_refusals
    }

    pub(super) fn reset(&mut self) {
        self.key = None;
        self.repeats = 0;
    }

    pub(super) fn note_success(&mut self, root: &Path, tool: &str, arguments: &Value) {
        if tool != "Read" || self.missing_reads.is_empty() {
            return;
        }
        let Some(raw) = arguments.get("path").and_then(Value::as_str) else {
            return;
        };
        let Ok(normalization) = crate::tools::path_guard::normalize_workspace_path(root, raw)
        else {
            return;
        };
        let path = normalization
            .as_ref()
            .map_or(raw, |value| value.relative.as_str());
        if let Ok(path) = crate::tools::path_guard::resolve_existing(root, path) {
            self.missing_reads.remove(&path);
        }
    }

    pub(super) fn note_container_success(&mut self, root: &Path, tool: &str, arguments: &Value) {
        if crate::tools::workspace_scope::snapshot().is_none() {
            self.note_success(root, tool, arguments);
            return;
        }
        if tool == "Read" && !self.missing_reads.is_empty() {
            if let Some(raw) = arguments.get("path").and_then(Value::as_str)
                && let Some(path) =
                    crate::tools::workspace_scope::paths::container_read_key(root, raw)
            {
                self.missing_reads.remove(&path);
            }
            return;
        }
        self.note_success(root, tool, arguments);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mode::ExecutionMode;
    use crate::tools::registry::{ToolContext, ToolRegistry};
    use crate::tools::workspace_policy::WorkspacePolicy;
    use serde_json::json;

    #[test]
    fn only_a_successful_read_of_the_missing_target_resolves_its_count() {
        let root = tempfile::tempdir().unwrap();
        let context = ToolContext {
            root: root.path().into(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: true,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: None,
            expected_paths: vec![],
            protected_paths: vec![],
        };
        let registry = ToolRegistry::default();
        let mut state = RecoverableToolErrorState::default();
        let missing = registry
            .execute("Read", &json!({"path":"a"}), &context)
            .unwrap_err();
        assert_eq!(state.record("Read", &missing), 1);
        registry
            .execute("Write", &json!({"path":"a", "content":"created"}), &context)
            .unwrap();
        state.reset();
        state.note_success(root.path(), "Write", &json!({"path":"a"}));
        std::fs::remove_file(root.path().join("a")).unwrap();
        let missing = registry
            .execute("Read", &json!({"path":"./a"}), &context)
            .unwrap_err();
        assert_eq!(state.record("Read", &missing), 2);
        registry
            .execute(
                "Write",
                &json!({"path":"a", "content":"recreated"}),
                &context,
            )
            .unwrap();
        registry
            .execute("Read", &json!({"path":"./a"}), &context)
            .unwrap();
        state.note_success(root.path(), "Read", &json!({"path":"./a"}));
        std::fs::remove_file(root.path().join("a")).unwrap();
        let missing = registry
            .execute("Read", &json!({"path":"a"}), &context)
            .unwrap_err();
        assert_eq!(state.record("Read", &missing), 1);
    }

    /// Issue #1236: an escape refusal accumulates for the whole run, so a
    /// different path on every attempt cannot reset the count.
    #[test]
    fn workspace_path_rejections_accumulate_across_different_paths_and_successes() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a.txt"), "ok").unwrap();
        let context = ToolContext {
            root: root.path().into(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: None,
            expected_paths: vec![],
            protected_paths: vec![],
        };
        let registry = ToolRegistry::default();
        let mut state = RecoverableToolErrorState::default();
        for (index, path) in ["/tmp_check.py", "/tmp_other.py", "../escape.txt"]
            .iter()
            .enumerate()
        {
            let err = registry
                .execute("Write", &json!({"path":path, "content":"no"}), &context)
                .unwrap_err();
            assert!(
                state.is_recoverable_workspace_path_rejection(&err),
                "{err:#}"
            );
            state.record("Write", &err);
            assert_eq!(state.workspace_path_rejections(), index + 1);
            // A success and the per-error streak reset do not touch the run total.
            registry
                .execute("Read", &json!({"path":"a.txt"}), &context)
                .unwrap();
            state.reset();
            assert_eq!(state.workspace_path_rejections(), index + 1);
        }
        assert!(!state.workspace_path_rejection_limit_reached());
        for _ in 0..WORKSPACE_PATH_REJECTION_RUN_LIMIT {
            let err = anyhow::anyhow!("path escapes workspace; use workspace-relative paths");
            state.record("Write", &err);
        }
        assert!(state.workspace_path_rejection_limit_reached());
    }

    /// Issue #1236: the symlink and NUL-byte refusals keep the safety side and are
    /// never counted as recoverable, even though they share the confinement kind.
    #[test]
    fn symlink_and_nul_refusals_stay_hard_errors() {
        let mut state = RecoverableToolErrorState::default();
        for message in [
            "symlink_write_blocked: refusing to write through f.txt",
            "path contains NUL byte; use workspace-relative paths",
            "path escapes workspace through existing component /w/link; use workspace-relative paths",
        ] {
            let err = anyhow::anyhow!("{message}");
            assert!(
                !state.is_recoverable_workspace_path_rejection(&err),
                "{message}"
            );
            state.record("Write", &err);
            assert_eq!(state.workspace_path_rejections(), 0, "{message}");
        }
    }

    #[test]
    fn the_default_stops_on_the_third_occurrence() {
        assert_eq!(
            crate::config::DEFAULT_RECOVERABLE_TOOL_ERROR_REPEAT_LIMIT,
            3,
        );
        assert_eq!(WORKSPACE_PATH_REJECTION_RUN_LIMIT, 5);
    }
}
