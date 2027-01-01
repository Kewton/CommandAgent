use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::tools::registry::tool_error_kind;
use crate::tools::workspace_scope::script_call::{SHELL_REFUSAL, earlier_error, is_refusal};

/// Issue #1236: refusals of a path outside the workspace are counted for the whole
/// run, not just consecutively, because a model can reword the path to escape the
/// per-error streak. The refusal itself is unchanged; only the stop is bounded.
pub(super) const WORKSPACE_PATH_REJECTION_RUN_LIMIT: usize = 5;

#[derive(Debug, Default)]
pub(super) struct RecoverableToolErrorState {
    // Issue #1660: two streaks of equal keys, so that a run never stops later
    // than by the second one, which is the rule of before. The first one counts
    // the refused shell forms of the container scope as one.
    streak: Streak,
    earlier: Streak,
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

#[derive(Debug, Default)]
struct Streak {
    key: Option<String>,
    repeats: usize,
}

impl Streak {
    fn record(&mut self, key: String) -> usize {
        if self.key.as_deref() == Some(key.as_str()) {
            self.repeats += 1;
        } else {
            self.key = Some(key);
            self.repeats = 1;
        }
        self.repeats
    }
}

/// The key of an error by its own text.
fn key_of(tool_name: &str, err: &anyhow::Error) -> String {
    let kind = tool_error_kind(err);
    if let Some(access) = crate::tools::hidden_path::access_from_error(err) {
        format!("hidden_path:{}", access.path)
    } else if kind == "command_timeout" {
        format!(
            "{tool_name}:{kind}:{}",
            super::command_timeout_similarity_key(&err.to_string())
        )
    } else {
        format!("{tool_name}:{kind}:{err}")
    }
}

impl RecoverableToolErrorState {
    pub(super) fn record(&mut self, tool_name: &str, err: &anyhow::Error) -> usize {
        if let Some(path) = crate::tools::read_missing::missing_read_path(err) {
            let count = self.missing_reads.entry(path.to_path_buf()).or_default();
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
        let own = key_of(tool_name, err);
        let message = err.to_string();
        let (key, earlier) = if is_refusal(&message) {
            // Neither the command, the word nor the reason. The kind is not read
            // from the text, which may name a path that holds another kind.
            let earlier =
                earlier_error(&message).map(|earlier| key_of(tool_name, &anyhow::anyhow!(earlier)));
            (
                format!("{tool_name}:bash_path_confinement_error:{SHELL_REFUSAL}"),
                earlier.unwrap_or(own),
            )
        } else {
            (own.clone(), own)
        };
        self.streak.record(key).max(self.earlier.record(earlier))
    }

    /// Issue #1236: whether this error is a workspace-escape refusal the loop may
    /// hand back to the model. The refusal still happened and nothing was written.
    pub(super) fn is_recoverable_workspace_path_rejection(&self, err: &anyhow::Error) -> bool {
        crate::tools::path_guard::recoverable_workspace_path_rejection(err)
            || crate::tools::workspace_scope::paths::is_record_refusal(err)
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
        self.streak = Streak::default();
        self.earlier = Streak::default();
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
    use super::super::runtime_bash_workspace_policy as policy;
    use super::super::{RunSessionStepKind, RuntimeBashPolicyDecision};
    use super::*;
    use crate::mode::ExecutionMode;
    use crate::tools::registry::{ToolContext, ToolRegistry};
    use crate::tools::workspace_policy::WorkspacePolicy;
    use crate::tools::workspace_scope::script_call::is_form;
    use serde_json::json;
    use std::collections::BTreeSet;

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

    /// Issue #1660: one key for a refused shell form, on both paths.
    #[test]
    fn refused_shell_forms_share_one_count() {
        let mark = crate::tools::workspace_scope::script_call::SHELL_REFUSAL;
        let error = |text: &str| anyhow::anyhow!("bash_path_confinement_error: {text}");
        let mut state = RecoverableToolErrorState::default();
        // The check before the call, then the call itself.
        let before = error(&format!("{mark} (`bash`): one kind. Path check: a"));
        let call = error(&format!("{mark} (`zsh`): another kind. Path check: b"));
        assert_eq!(state.record("Bash", &before), 1);
        assert_eq!(state.record("Bash", &call), 2);
        assert_eq!(state.record("Bash", &before), 3);
        // Other refusals are still told apart by their text. The one that was
        // the text of the last refusal before this Issue counts on from it.
        assert_eq!(state.record("Bash", &error("a")), 2);
        assert_eq!(state.record("Bash", &error("b")), 1);
    }

    /// The files that the tables of the script call name.
    fn workspace(root: &Path) {
        let outside = root.parent().unwrap().join("outside");
        for folder in ["ssl", "tools", "folder.sh", ".commandagent"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        std::fs::create_dir_all(&outside).unwrap();
        for script in [
            "gen.sh",
            "ssl/gen.sh",
            "tools/check.sh",
            ".commandagent/x.sh",
        ] {
            std::fs::write(root.join(script), "echo ran\n").unwrap();
        }
        std::fs::write(outside.join("out.sh"), "echo outside\n").unwrap();
        std::fs::write(root.join("a.txt"), "notes\n").unwrap();
        std::fs::write(root.join(".env"), "KEY=fake\n").unwrap();
        for (target, link) in [
            (root.join("gen.sh"), "link-in.sh"),
            (outside.join("out.sh"), "link-out.sh"),
            (root.join(".commandagent/x.sh"), "link-record.sh"),
            (root.join("ssl"), "dirlink"),
            (outside.clone(), "dirlink-out"),
        ] {
            std::os::unix::fs::symlink(target, root.join(link)).unwrap();
        }
        let made = std::process::Command::new("mkfifo")
            .args([root.join("fifo.sh"), root.join("ssl/fifo.sh")])
            .status()
            .unwrap();
        assert!(made.success());
    }

    /// A workspace under the container scope, and the two texts that reach the
    /// count: of the check before the call, and of the call itself.
    struct Paths {
        _base: tempfile::TempDir,
        root: PathBuf,
        _scope: crate::tools::workspace_scope::ScopeGuard,
        _sandbox: crate::tools::os_sandbox::SandboxTestState,
    }

    impl Paths {
        fn new() -> Self {
            Self::in_scope(true)
        }

        fn in_scope(container: bool) -> Self {
            let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
            let base = tempfile::tempdir().unwrap();
            let root = base.path().canonicalize().unwrap().join("workspace");
            workspace(&root);
            let _scope = crate::tools::workspace_scope::install_for_test(
                container,
                &root,
                &base.path().join("home"),
                &base.path().join("home/state"),
                None,
                &base.path().join("spill"),
            );
            Self {
                _base: base,
                root,
                _scope,
                _sandbox,
            }
        }

        fn before_in(&self, step: RunSessionStepKind, command: &str) -> anyhow::Error {
            let mut decision = RuntimeBashPolicyDecision::for_step(step, command, &self.root);
            policy::attach_bash_access(&mut decision, command, &self.root, &[]);
            let decision = policy::apply_with_allowed_read_dirs(decision, command, &self.root, &[]);
            assert!(decision.blocked, "{command}");
            anyhow::anyhow!("{}: {}", decision.policy_error_kind, decision.reason)
        }

        fn before(&self, command: &str) -> anyhow::Error {
            self.before_in(RunSessionStepKind::Implement, command)
        }

        /// The call without an answer of the check, so nothing is relaxed.
        fn call(&self, command: &str) -> anyhow::Error {
            crate::tools::bash::run(command, &self.root, false).expect_err(command)
        }
    }

    fn counts(errors: &[anyhow::Error]) -> Vec<usize> {
        let mut state = RecoverableToolErrorState::default();
        errors
            .iter()
            .map(|error| state.record("Bash", error))
            .collect()
    }

    #[test]
    fn three_refused_shell_forms_stop_on_each_path_and_on_a_mix() {
        let paths = Paths::new();
        let forms = [
            "bash -e ssl/gen.sh",
            "source ssl/gen.sh",
            "eval \"bash ssl/gen.sh\"",
        ];
        assert_eq!(counts(&forms.map(|form| paths.before(form))), [1, 2, 3]);
        assert_eq!(counts(&forms.map(|form| paths.call(form))), [1, 2, 3]);
        let mix = [
            paths.call(". ssl/gen.sh"),
            paths.before("alias r=bash; r ssl/gen.sh"),
            paths.call("echo x && zsh ../x.sh"),
        ];
        assert_eq!(counts(&mix), [1, 2, 3]);
    }

    /// The other files that write `<shell text>` keep their own string: each
    /// refusal of theirs has to reach the same count.
    #[test]
    fn every_place_that_refuses_a_shell_text_reaches_the_count() {
        let paths = Paths::new();
        let places = [
            ("source ssl/gen.sh", "path reference"),
            ("eval \"echo 'a\"", "shell text"),
            ("bash 'unterminated", "unreadable shell text"),
        ];
        for (command, operation) in places {
            let rejection = crate::tools::bash::path_confinement_rejection(command, &paths.root)
                .expect(command);
            assert_eq!(rejection.operation, operation, "{command}");
        }
        assert_eq!(
            counts(&places.map(|(command, _)| paths.before(command))),
            [1, 2, 3]
        );
        assert_eq!(
            counts(&places.map(|(command, _)| paths.call(command))),
            [1, 2, 3]
        );
        // The three have three texts, which did not add up on develop.
        let mut develop = Develop::default();
        let then = places.map(|(command, _)| {
            let found = crate::tools::bash::path_confinement_rejection(command, &paths.root)
                .expect(command);
            let text = format!("bash_path_confinement_error: {}", found.reason);
            develop.record("Bash", &anyhow::anyhow!(text))
        });
        assert_eq!(then, [1, 1, 1]);
    }

    /// A refusal without a shell and without a shell text keeps the text, and so
    /// the key, that it had before this Issue.
    #[test]
    fn a_refusal_of_something_else_keeps_its_text_and_count() {
        use RunSessionStepKind::{Implement, Verify};
        let paths = Paths::new();
        let shown = |error: anyhow::Error| {
            error
                .to_string()
                .replace(&*paths.root.to_string_lossy(), "{root}")
        };
        let before = [
            (
                Verify,
                "cat ../a",
                "relative path `../a` resolves outside current workspace root `{root}`",
            ),
            (
                Verify,
                "cat ../b",
                "relative path `../b` resolves outside current workspace root `{root}`",
            ),
            (
                Verify,
                "cp a.txt ../c",
                "Bash cp target `../c` is outside the Gate 1 workspace boundary: path may not contain ..; use workspace-relative paths",
            ),
            (
                Implement,
                "cat \"$D/file\"",
                "relative path `$D/file` is a read argument whose expanded value cannot be proven to remain in the workspace and resolves outside current workspace root `{root}`",
            ),
            (
                Verify,
                "cat ../missing",
                "relative path `../missing` resolves outside current workspace root `{root}`",
            ),
        ];
        for (step, command, reason) in before {
            assert_eq!(
                shown(paths.before_in(step, command)),
                format!("bash_path_confinement_error: {reason}"),
                "{command}"
            );
        }
        let call = [
            (
                "cat ../a",
                "bash_path_confinement_error: rejected relative path `../a` outside current workspace root `{root}`; use workspace-relative path `.`; workspace相対で再実行せよ: .",
            ),
            (
                "cp a.txt ../c",
                "bash_path_confinement_error: Bash cp target `../c` is outside the Gate 1 workspace boundary: path may not contain ..; use workspace-relative paths; use workspace-relative path `.`; workspace相対で再実行せよ: .; Bash may create, modify, or delete only within current workspace root `{root}`",
            ),
            (
                "cat \"$D/file\"",
                "bash_path_confinement_error: rejected relative path `$D/file` outside current workspace root `{root}`; use workspace-relative path `file`; workspace相対で再実行せよ: file",
            ),
            (
                "cat ../missing",
                "bash_path_confinement_error: rejected relative path `../missing` outside current workspace root `{root}`; use workspace-relative path `.`; workspace相対で再実行せよ: .",
            ),
            (
                "cat .env",
                "workspace_policy_blocked: `.env` is a protected credential path (bash_reference); CommandAgent does not read or write workspace credentials. Keep real secrets outside the agent workspace and edit templates; #502 tracks dynamic/indirect Bash exfiltration isolation",
            ),
        ];
        for (command, text) in call {
            assert_eq!(shown(paths.call(command)), text, "{command}");
        }
        // The protected file is refused by the policy of a verify step.
        let protected = paths.before_in(Verify, "cat .env");
        assert_eq!(
            protected.to_string(),
            "verify_command_policy_error: verify command is blocked"
        );
        assert_eq!(
            counts(&[
                paths.before("bash -e ssl/gen.sh"),
                protected,
                paths.before("bash -e ssl/gen.sh"),
            ]),
            [1, 1, 1]
        );
        // Three different ones do not add up, on either path.
        let checked = before.map(|(step, command, _)| paths.before_in(step, command));
        assert_eq!(counts(&checked), [1, 1, 1, 1, 1]);
        assert_eq!(
            counts(&call.map(|(command, _)| paths.call(command))),
            [1, 1, 1, 1, 1]
        );
        // Between two shell refusals each starts the count again, as before.
        for (command, _) in call {
            let series = [
                paths.before("bash -e ssl/gen.sh"),
                paths.call(command),
                paths.before("bash -e ssl/gen.sh"),
            ];
            assert_eq!(counts(&series), [1, 1, 1], "{command}");
        }
    }

    #[test]
    fn forms_with_one_earlier_text_stop_in_turn_on_each_path() {
        let paths = Paths::new();
        for series in [
            [
                "bash \"$D/gen.sh\"",
                "source \"$D/gen.sh\"",
                "\"$D/gen.sh\"",
            ],
            ["bash \"$f\"", "source \"$f\"", "bash \"$f\""],
            ["source \"$f\"", "bash \"$f\"", "source \"$f\""],
            [
                "cd .. && bash gen.sh",
                "cd .. && source gen.sh",
                "cd .. && bash gen.sh",
            ],
        ] {
            let before = series.map(|command| paths.before(command));
            assert_eq!(counts(&before).last(), Some(&3), "{series:?}");
            let call = series.map(|command| paths.call(command));
            assert_eq!(counts(&call).last(), Some(&3), "{series:?}");
        }
    }

    #[test]
    fn a_refused_script_counts_with_the_text_of_before() {
        let paths = Paths::new();
        let answered = |command: &str| {
            crate::tools::workspace_scope::bash_run_for_test(command, &paths.root)
                .expect_err(command)
        };
        // Both had the text of the path check about `link-out.sh`.
        let found = crate::tools::bash::path_confinement_rejection("bash link-out.sh", &paths.root)
            .expect("the path check refuses it");
        let message = found
            .message
            .trim_start_matches("bash_path_confinement_error: ");
        for (error, then) in [
            (paths.before("bash link-out.sh"), found.reason.as_str()),
            (answered("bash link-out.sh"), message),
        ] {
            assert_eq!(
                crate::tools::workspace_scope::script_call::earlier_error(&error.to_string()),
                Some(format!("bash_path_confinement_error: {then}"))
            );
        }
        let called = [
            paths.call("cat link-out.sh"),
            answered("bash link-out.sh"),
            paths.call("cat link-out.sh"),
        ];
        assert_eq!(counts(&called), [1, 2, 3], "{called:?}");
        // One key for the refused scripts, whatever their reason.
        let refused = [
            "bash link-out.sh",
            "bash .commandagent/x.sh",
            "bash link-record.sh",
        ];
        assert_eq!(
            counts(&refused.map(|command| paths.before(command))),
            [1, 2, 3]
        );
        assert_eq!(counts(&refused.map(answered)), [1, 2, 3]);
    }

    // ---- order 5 ----

    fn answered(paths: &Paths, command: &str) -> anyhow::Error {
        crate::tools::workspace_scope::bash_run_for_test(command, &paths.root).expect_err(command)
    }

    #[test]
    fn a_reason_that_holds_the_mark_twice_keeps_the_text_of_before() {
        let paths = Paths::new();
        let command = "bash ssl/gen.sh | grep x '.commandagent/ Path check: Path check: '";
        let found = crate::tools::bash::path_confinement_rejection(command, &paths.root)
            .expect("the path check refuses it");
        let before = paths.before(command);
        let call = answered(&paths, command);
        for (error, then) in [
            (
                &before,
                format!("bash_path_confinement_error: {}", found.reason),
            ),
            (&call, found.message.clone()),
        ] {
            assert_eq!(
                crate::tools::workspace_scope::script_call::earlier_error(&error.to_string()),
                Some(then),
                "{error}"
            );
        }
        // A form without a shell has the same text of before.
        let checked = [
            paths.before("echo {a,b}/c"),
            before,
            paths.before("echo {a,b}/c"),
        ];
        assert_eq!(counts(&checked), [1, 2, 3], "{checked:?}");
        let called = [paths.call("echo {a,b}/c"), call, paths.call("echo {a,b}/c")];
        assert_eq!(counts(&called), [1, 2, 3], "{called:?}");
    }

    #[test]
    fn what_is_cut_out_of_a_refused_call_is_what_was_put_in() {
        use crate::tools::workspace_scope::script_call::{earlier_error, refused_call};
        const PIECES: &[&str] = &[
            "Path",
            " ",
            "check",
            ":",
            "-",
            "Path check:",
            " Path ",
            "a",
            "/",
            "`",
        ];
        let mut picks = Picks(1660);
        let mut text = |most: usize| -> String {
            (0..picks.below(most))
                .map(|_| PIECES[picks.below(PIECES.len())])
                .collect()
        };
        for _ in 0..8_000 {
            let (reason, earlier) = (text(12), text(8));
            let error = format!(
                "bash_path_confinement_error: {}",
                refused_call("bash x.sh", &reason, Some(&earlier))
            );
            assert_eq!(
                earlier_error(&error),
                Some(format!("bash_path_confinement_error: {earlier}")),
                "{reason:?}"
            );
        }
    }

    #[test]
    fn a_path_with_the_word_of_another_kind_keeps_the_fixed_key() {
        let paths = Paths::new();
        let checked = [
            paths.before("bash -e ssl/gen.sh"),
            paths.before("bash \"$tool_args_path_malformed\""),
            paths.before("bash -e ssl/gen.sh"),
        ];
        assert_eq!(counts(&checked), [1, 2, 3], "{checked:?}");
    }

    #[test]
    fn a_refused_script_with_a_display_placeholder_is_recorded_as_before() {
        let paths = Paths::new();
        let command = "bash link-out.sh | grep '<user>'";
        let mut decision = RuntimeBashPolicyDecision::for_step(
            RunSessionStepKind::Implement,
            command,
            &paths.root,
        );
        policy::attach_bash_access(&mut decision, command, &paths.root, &[]);
        let decision = policy::apply_with_allowed_read_dirs(decision, command, &paths.root, &[]);
        assert!(decision.blocked);
        assert_eq!(decision.violation_kind, "workspace_path_placeholder");
        assert!(decision.reason.starts_with("placeholder path detected;"));
        assert!(
            paths
                .root
                .join(".commandagent/evidence/bash-placeholders")
                .is_dir()
        );
    }

    /// The `<shell text>` refusals without a shell keep the text of develop
    /// 5100a737 and its key.
    #[test]
    fn a_shell_text_without_a_shell_keeps_the_text_of_before() {
        let paths = Paths::new();
        let shown = |error: anyhow::Error| {
            error
                .to_string()
                .replace(&*paths.root.to_string_lossy(), "{root}")
        };
        const CHECKED: &str = "bash_path_confinement_error: relative path `<shell text>` is a read argument whose expanded value cannot be proven to remain in the workspace and resolves outside current workspace root `{root}`";
        const CALLED: &str = "bash_path_confinement_error: rejected relative path `<shell text>` outside current workspace root `{root}`; use a workspace-relative path such as `./scripts/x.sh`, write each brace word separately, or place `/` inside single quotes";
        for command in [
            "echo {a,b}/c",
            "cat {ssl,tools}/gen.sh",
            "echo \"$x/y\"",
            "echo \"a $b\" ./c",
            "echo $HOME/x",
            "cat <(ls ssl/)",
        ] {
            assert_eq!(shown(paths.before(command)), CHECKED, "{command}");
            assert_eq!(shown(paths.call(command)), CALLED, "{command}");
            let same = [command; 3].map(|command| paths.before(command));
            assert_eq!(counts(&same), [1, 2, 3], "{command}");
        }
        // Three texts of before that differ do not add up.
        let different = ["echo {a,b}/c", "tee 'un", "watch \"echo 'a\""];
        assert_eq!(
            counts(&different.map(|command| paths.before(command))),
            [1, 1, 1]
        );
        assert_eq!(
            counts(&different.map(|command| paths.call(command))),
            [1, 1, 1]
        );
    }

    #[test]
    fn the_shell_builtins_stop_in_turn_on_each_path() {
        let paths = Paths::new();
        for series in [
            [
                "source ssl/gen.sh",
                ". ssl/gen.sh",
                "eval \"bash ssl/gen.sh\"",
            ],
            [
                "alias r=bash; r ssl/gen.sh",
                "bash -e ssl/gen.sh",
                "builtin source ssl/gen.sh",
            ],
            [
                "command . ssl/gen.sh",
                "eval \"echo 'a\"",
                "bash 'unterminated",
            ],
        ] {
            assert_eq!(
                counts(&series.map(|command| paths.before(command))),
                [1, 2, 3],
                "{series:?}"
            );
            assert_eq!(
                counts(&series.map(|command| paths.call(command))),
                [1, 2, 3],
                "{series:?}"
            );
        }
    }

    /// The count of develop 5100a737: the streak part of `record` and `reset` of
    /// its `recoverable_tool_errors.rs`, copied.
    #[derive(Default)]
    struct Develop {
        key: Option<String>,
        repeats: usize,
    }

    impl Develop {
        fn record(&mut self, tool_name: &str, err: &anyhow::Error) -> usize {
            let kind = tool_error_kind(err);
            let key = if let Some(access) = crate::tools::hidden_path::access_from_error(err) {
                format!("hidden_path:{}", access.path)
            } else if kind == "command_timeout" {
                format!(
                    "{tool_name}:{kind}:{}",
                    super::super::command_timeout_similarity_key(&err.to_string())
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

        fn reset(&mut self) {
            self.key = None;
            self.repeats = 0;
        }
    }

    /// The commands beside the tables, with the kind that each one stands for.
    const BESIDE: &[(&str, &str)] = &[
        ("variable path", "cat \"$D/file\""),
        ("variable path", "bash \"$D/gen.sh\""),
        ("variable path", "source \"$D/gen.sh\""),
        ("variable path", "\"$D/gen.sh\""),
        ("variable path", "bash \"$f\""),
        ("variable path", "source \"$f\""),
        ("cd ..", "cd .. && bash gen.sh"),
        ("cd ..", "cd .. && source gen.sh"),
        ("cd ..", "cd .. && ./gen.sh"),
        ("source", "source ssl/gen.sh"),
        ("source", "source tools/check.sh"),
        (".", ". ssl/gen.sh"),
        ("eval", "eval \"bash ssl/gen.sh\""),
        ("alias", "alias r=bash; r ssl/gen.sh"),
        ("ordinary read", "cat ../a"),
        ("ordinary read", "cat ../b"),
        ("ordinary read", "cat .env"),
        ("ordinary read", "cat link-out.sh"),
        ("script refused", "bash link-out.sh"),
        ("script refused", "sh ./link-out.sh"),
        ("script refused", "bash .commandagent/x.sh"),
        ("script refused", "bash link-record.sh"),
        ("ordinary write", "cp a.txt ../c"),
        ("ordinary write", "echo x > ../d"),
        ("unreadable, write guard", "tee 'unterminated"),
        ("unreadable, shell text", "watch \"echo 'a\""),
        ("unreadable, shell text", "eval \"echo 'a\""),
        ("no shell", "echo {a,b}/c"),
        ("no shell", "cat {ssl,tools}/gen.sh"),
        ("no shell", "echo \"$x/y\""),
        ("no shell", "echo \"a $b\" ./c"),
        ("no shell", "echo $HOME/x"),
        ("no shell", "cat <(ls ssl/)"),
    ];

    /// The command words of the tables of `tests/container_script_call.rs`.
    fn table_forms() -> Vec<String> {
        let source = include_str!("../../../tests/container_script_call.rs");
        let tables = &source[source.find("\nconst RELAXED_FORM").unwrap()
            ..source.find("\nconst ENV_CHILD").unwrap()];
        let mut forms = Vec::new();
        for block in tables.split("&[Row] = &[").skip(1) {
            let block = &block[..block.find("\n];").unwrap()];
            let mut chars = block
                .lines()
                .filter(|line| !line.trim_start().starts_with("//"));
            let block = chars.by_ref().collect::<Vec<_>>().join("\n");
            let mut chars = block.chars();
            while let Some(ch) = chars.next() {
                if ch != '"' {
                    continue;
                }
                let mut form = String::new();
                while let Some(ch) = chars.next() {
                    match ch {
                        '"' => break,
                        '\\' => match chars.next().unwrap() {
                            'n' => form.push('\n'),
                            escaped @ ('"' | '\\') => form.push(escaped),
                            other => panic!("escape \\{other} is not read"),
                        },
                        ch => form.push(ch),
                    }
                }
                forms.push(form);
            }
        }
        assert!(forms.len() > 200, "{}", forms.len());
        forms
    }

    struct Sample {
        kind: String,
        /// The error that the count of this Issue gets.
        now: anyhow::Error,
        /// The error that develop gave for the same command on the same path.
        then: anyhow::Error,
    }

    impl Sample {
        fn marked(&self) -> bool {
            is_refusal(&self.now.to_string())
        }
    }

    /// Every refusal of the tables and of `BESIDE`, on both paths.
    fn samples(paths: &Paths) -> Vec<Sample> {
        let container = crate::tools::workspace_scope::snapshot().is_some();
        let root = paths.root.to_string_lossy().to_string();
        let base = paths.root.parent().unwrap();
        let fill = |form: &str| {
            form.replace("{ws}", &root)
                .replace("{home}", &base.join("home").to_string_lossy())
                .replace("{out}", &base.join("outside").to_string_lossy())
        };
        let mut commands: Vec<(Option<&str>, String)> = BESIDE
            .iter()
            .map(|(kind, command)| (Some(*kind), command.to_string()))
            .collect();
        for form in table_forms() {
            for shell in ["bash", "sh"] {
                commands.push((None, fill(&form.replace("{sh}", shell))));
            }
        }
        commands.sort_by_key(|(kind, command)| (command.clone(), kind.is_none()));
        commands.dedup_by(|later, first| later.1 == first.1);
        let mut samples = Vec::new();
        for (kind, command) in commands {
            let rejection = crate::tools::bash::path_confinement_rejection(&command, &paths.root);
            let mut errors = Vec::new();
            for step in [RunSessionStepKind::Implement, RunSessionStepKind::Verify] {
                let mut decision = RuntimeBashPolicyDecision::for_step(step, &command, &paths.root);
                policy::attach_bash_access(&mut decision, &command, &paths.root, &[]);
                let decision =
                    policy::apply_with_allowed_read_dirs(decision, &command, &paths.root, &[]);
                if decision.blocked {
                    let now = format!("{}: {}", decision.policy_error_kind, decision.reason);
                    let then = rejection
                        .as_ref()
                        .map(|found| format!("bash_path_confinement_error: {}", found.reason));
                    errors.push((now, then));
                    // The call with the answer of the check: blocked, so it
                    // does not run.
                    if matches!(step, RunSessionStepKind::Implement) && container {
                        let now =
                            crate::tools::workspace_scope::bash_run_for_test(&command, &paths.root)
                                .map(|_| String::new())
                                .unwrap_or_else(|error| error.to_string());
                        if !now.is_empty() {
                            let then = rejection.as_ref().map(|found| found.message.clone());
                            errors.push((now, then));
                        }
                    }
                }
            }
            // Only a command that the path check refuses, or that reads the
            // protected file, is certain not to run.
            if rejection.is_some() || command == "cat .env" {
                let now = paths.call(&command).to_string();
                errors.push((now, rejection.as_ref().map(|found| found.message.clone())));
            }
            assert!(
                kind.is_none() || !container || !errors.is_empty(),
                "{command} is not refused"
            );
            for (now, then) in errors {
                // A marked refusal has a text of its own. So may a refusal of
                // a script form: the path check says what its text was.
                let of_script_form =
                    is_form(&command) && now.starts_with("bash_path_confinement_error: ");
                let then = match then {
                    Some(then) if is_refusal(&now) || of_script_form => then,
                    _ => now.clone(),
                };
                let kind = kind.map(str::to_string).unwrap_or_else(|| {
                    let reason = now.split_once("): ").map_or("no shell", |(_, rest)| {
                        rest.split_once('.').map_or(rest, |(reason, _)| reason)
                    });
                    format!(
                        "table: {}",
                        if is_refusal(&now) { reason } else { "unmarked" }
                    )
                });
                samples.push(Sample {
                    kind,
                    now: anyhow::anyhow!(now),
                    then: anyhow::anyhow!(then),
                });
            }
        }
        samples
    }

    /// A fixed sequence, so that a failure comes back.
    struct Picks(u64);

    impl Picks {
        fn below(&mut self, bound: usize) -> usize {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 33) as usize % bound
        }
    }

    /// What the series of one scope showed.
    #[derive(Default)]
    struct Seen {
        kinds: BTreeSet<String>,
        successes: usize,
        /// The kinds of the last three refusals where only this Issue stops.
        earlier: BTreeSet<BTreeSet<String>>,
    }

    fn run_series(samples: &[Sample]) -> Seen {
        let marked: Vec<&Sample> = samples.iter().filter(|sample| sample.marked()).collect();
        let plain: Vec<&Sample> = samples.iter().filter(|sample| !sample.marked()).collect();
        let beside: Vec<&Sample> = samples
            .iter()
            .filter(|sample| !sample.kind.starts_with("table: "))
            .collect();
        let all: Vec<&Sample> = samples.iter().collect();
        let pools: Vec<Vec<&Sample>> = [all, marked, plain, beside]
            .into_iter()
            .filter(|pool| !pool.is_empty())
            .collect();
        let mut picks = Picks(1660);
        let mut seen = Seen::default();
        for series in 0..8_000 {
            let pool = &pools[series % pools.len()];
            // A few refusals in turn, so that equal texts come back.
            let few: Vec<&Sample> = (0..1 + picks.below(4))
                .map(|_| pool[picks.below(pool.len())])
                .collect();
            let mut state = RecoverableToolErrorState::default();
            let mut develop = Develop::default();
            let (mut run_of_marked, mut any_marked) = (0, false);
            let mut last: Vec<String> = Vec::new();
            for _ in 0..1 + picks.below(8) {
                let (now, then, sample) = match picks.below(10) {
                    0 => {
                        state.reset();
                        develop.reset();
                        seen.successes += 1;
                        run_of_marked = 0;
                        last.clear();
                        continue;
                    }
                    1 => {
                        let other = anyhow::anyhow!("missing string argument `command`");
                        (
                            state.record("Bash", &other),
                            develop.record("Bash", &other),
                            None,
                        )
                    }
                    _ => {
                        let sample = few[picks.below(few.len())];
                        assert_eq!(
                            state.is_recoverable_workspace_path_rejection(&sample.now),
                            state.is_recoverable_workspace_path_rejection(&sample.then),
                            "{}",
                            sample.now
                        );
                        (
                            state.record("Bash", &sample.now),
                            develop.record("Bash", &sample.then),
                            Some(sample),
                        )
                    }
                };
                let marked = sample.is_some_and(Sample::marked);
                any_marked |= marked;
                run_of_marked = if marked { run_of_marked + 1 } else { 0 };
                match sample {
                    Some(sample) => {
                        seen.kinds.insert(sample.kind.clone());
                        last.push(sample.kind.clone());
                    }
                    None => last.clear(),
                }
                let text = sample.map(|sample| sample.now.to_string());
                assert!(now >= then, "stops later than on develop: {text:?}");
                assert!(now >= run_of_marked, "{run_of_marked} in a row: {text:?}");
                if !any_marked {
                    assert_eq!(now, then, "{text:?}");
                }
                if now >= 3 && then < 3 {
                    let three = &last[last.len().saturating_sub(3)..];
                    seen.earlier.insert(three.iter().cloned().collect());
                }
            }
        }
        seen
    }

    fn assert_every_kind(seen: &Seen) {
        for (kind, _) in BESIDE {
            assert!(seen.kinds.contains(*kind), "{kind} is in no series");
        }
        assert!(seen.successes > 1_000, "{}", seen.successes);
    }

    #[test]
    fn no_series_stops_later_than_on_develop() {
        let paths = Paths::new();
        let samples = samples(&paths);
        assert!(samples.iter().any(Sample::marked));
        let seen = run_series(&samples);
        assert_every_kind(&seen);
        // Listed for the report: what now stops earlier than on develop.
        let mut with: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for set in &seen.earlier {
            for kind in set {
                with.entry(kind)
                    .or_default()
                    .extend(set.iter().map(String::as_str));
            }
        }
        for (kind, others) in &with {
            println!("EARLIER [{kind}] with {others:?}");
        }
    }

    #[test]
    fn the_ordinary_scope_counts_as_develop_does() {
        let paths = Paths::in_scope(false);
        let samples = samples(&paths);
        assert!(!samples.iter().any(Sample::marked));
        let seen = run_series(&samples);
        assert_every_kind(&seen);
        assert!(seen.earlier.is_empty(), "{:?}", seen.earlier);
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
