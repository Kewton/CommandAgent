//! The one answer about a container Bash command. The pre-tool check, the Bash
//! tool and the OS wrapper all use this value, so they cannot disagree.

use std::path::{Path, PathBuf};

use super::bash_grammar::{is_readable, lex};
use super::bash_targets::{Judge, RootChange};
use super::{RecordSnapshot, bash_xargs, paths, script_call};
use crate::tools::bash::BashPathConfinementRejection;

/// What the container scope says about one command text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BashAnswer {
    /// Read completely and clear of every protected place.
    Relaxed,
    Refused(ContainerBashRefusal),
    /// Not relaxed: the ordinary checks of Bash decide. `relaxation_possible`
    /// is false where no spelling of the command would be relaxed.
    NotReadable {
        relaxation_possible: bool,
    },
}

impl BashAnswer {
    /// The answer for every caller that has no decision.
    pub(crate) const UNDECIDED: Self = Self::NotReadable {
        relaxation_possible: false,
    };

    pub(crate) fn is_relaxed(&self) -> bool {
        matches!(self, Self::Relaxed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ContainerBashRefusal {
    pub(crate) message: String,
    pub(crate) violation_kind: &'static str,
    /// A refusal of a script call that was not read before Issue #1660: the
    /// path check answered then, and its text still counts the repeats.
    pub(crate) of_script_call: bool,
}

impl ContainerBashRefusal {
    pub(super) fn from_rejection(rejection: &paths::Rejection, root: &Path) -> Self {
        Self::new(&rejection.message(), rejection.violation_kind(), root)
    }

    pub(super) fn parent(path: &str, root: &Path) -> Self {
        let reason = format!(
            "workspace_policy_blocked: `{path}` holds a protected credential, /proc, or CommandAgent record location; name a file or folder below it that is not protected"
        );
        Self::new(&reason, "workspace_path_outside_root", root)
    }

    fn leads_out(file: &str, root: &Path) -> Self {
        let reason = format!(
            "workspace_policy_blocked: the script `{file}` is a link that leads out of the workspace"
        );
        Self::new(&reason, "workspace_path_outside_root", root)
    }

    fn new(reason: &str, violation_kind: &'static str, root: &Path) -> Self {
        Self {
            message: format!(
                "bash_path_confinement_error: {reason}; current workspace root `{}`",
                root.display()
            ),
            violation_kind,
            of_script_call: false,
        }
    }

    pub(crate) fn reason(&self) -> &str {
        self.message
            .strip_prefix("bash_path_confinement_error: ")
            .unwrap_or(&self.message)
    }

    /// The fields of the existing confinement event.
    pub(crate) fn event_rejection(
        &self,
        command: &str,
        root: &Path,
    ) -> BashPathConfinementRejection {
        BashPathConfinementRejection {
            path: command.to_string(),
            root: paths::resolve_nearest_existing(root).display().to_string(),
            nearest_relative: String::new(),
            guidance:
                "use a path outside protected credential, /proc, and CommandAgent record locations"
                    .to_string(),
            operation: "path reference".to_string(),
            reason: self.reason().to_string(),
            message: self.message.clone(),
        }
    }
}

/// An answer together with the exact text it was made for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BashDecision {
    pub(crate) judged: String,
    pub(crate) answer: BashAnswer,
}

const NOT_READ_NOTICE: &str = "note: this command was handled without the container relaxation; simple commands with literal words are more likely to be relaxed";
const SEGMENTS_NOTICE: &str =
    "note: the segments of this command run without the container relaxation";

/// The line that tells the model why a command met a workspace limit, for the
/// text of the model alone: a refusal's type is found by its exact summary.
/// `split` says that the command ran in segments.
pub(crate) fn notice_for(
    result: &str,
    access: Option<&BashDecision>,
    split: bool,
) -> Option<&'static str> {
    let notice = match access?.answer {
        BashAnswer::NotReadable {
            relaxation_possible: true,
        } => NOT_READ_NOTICE,
        _ if split => SEGMENTS_NOTICE,
        _ => return None,
    };
    let limited = match outcome_kind(result) {
        Some(kind) => !kind.starts_with("Success") && is_denied(result),
        None => result.contains("bash_path_confinement_error"),
    };
    limited.then_some(notice)
}

/// The kind of a formatted outcome; a refusal is no outcome.
fn outcome_kind(result: &str) -> Option<&str> {
    result
        .strip_prefix("outcome: ")
        .or_else(|| result.strip_prefix("combined_outcome: "))
}

/// Whether the errors of an outcome name a right that the OS sandbox took away.
fn is_denied(result: &str) -> bool {
    let denied = result.split("\nstderr:\n").skip(1).any(|stderr| {
        let stderr = stderr
            .split("\n\nsegment ")
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        [
            "permission denied",
            "operation not permitted",
            "read-only file system",
        ]
        .iter()
        .any(|text| stderr.contains(text))
    });
    denied && crate::tools::os_sandbox::is_applied()
}

pub(crate) struct BashDecisionContext<'a> {
    pub(crate) root: &'a Path,
    /// Without the snapshot the protected places are not known.
    pub(crate) snapshot: Option<&'a RecordSnapshot>,
    pub(crate) allowed_read_dirs: &'a [PathBuf],
    pub(crate) relaxation_allowed: bool,
}

/// Decide with the scope installed on this thread.
pub(crate) fn decide_in_scope(
    text: &str,
    root: &Path,
    allowed_read_dirs: &[PathBuf],
    relaxation_allowed: bool,
) -> BashDecision {
    let snapshot = super::snapshot();
    decide_bash_access(
        text,
        &BashDecisionContext {
            root,
            snapshot: snapshot.as_deref(),
            allowed_read_dirs,
            relaxation_allowed,
        },
    )
}

/// Read the command, compare it with the protected places, and answer. Nothing
/// is run or emitted; the file system is read for links and pattern matches.
pub(crate) fn decide_bash_access(text: &str, context: &BashDecisionContext<'_>) -> BashDecision {
    BashDecision {
        judged: text.to_string(),
        answer: answer(text, context),
    }
}

fn answer(text: &str, context: &BashDecisionContext<'_>) -> BashAnswer {
    let home = context.snapshot.map(|snapshot| snapshot.home.as_path());
    if let Some(refusal) = always_refused(text, context.root, home) {
        return BashAnswer::Refused(refusal);
    }
    let not_readable = BashAnswer::NotReadable {
        relaxation_possible: context.relaxation_allowed,
    };
    // Parts of the comparison read the scope of this thread, so both must be
    // the same.
    let own = super::snapshot();
    let is_own = |snapshot: &&RecordSnapshot| {
        own.as_deref()
            .is_some_and(|own| std::ptr::eq(own, *snapshot))
    };
    let Some(snapshot) = context
        .snapshot
        .filter(is_own)
        .filter(|_| context.relaxation_allowed)
    else {
        return not_readable;
    };
    let judge = Judge::new(context.root, snapshot, context.allowed_read_dirs);
    let read = || lex(text).ok().filter(is_readable);
    let (script, leads_out, of_script_call) = match script_call::find(text, context.root) {
        Some(call) => (call.script, call.leads_out, read().is_none()),
        None => match read() {
            Some(script) => (script, None, false),
            None => return not_readable,
        },
    };
    let refused = |mut refusal: ContainerBashRefusal| {
        refusal.of_script_call = of_script_call;
        BashAnswer::Refused(refusal)
    };
    match judge.may_relax(&script) {
        Err(refusal) => refused(refusal),
        Ok(may_relax) => match leads_out {
            Some(file) => refused(ContainerBashRefusal::leads_out(&file, context.root)),
            None if may_relax && !is_rewritten(text, context.root) => BashAnswer::Relaxed,
            None => not_readable,
        },
    }
}

/// The checks that do not need a readable command.
fn always_refused(text: &str, root: &Path, home: Option<&Path>) -> Option<ContainerBashRefusal> {
    if bash_xargs::is_refused(text) {
        return Some(ContainerBashRefusal::new(
            "xargs delete target cannot be determined from the text",
            "workspace_path_unverifiable",
            root,
        ));
    }
    let home = home.unwrap_or(Path::new(""));
    let change = RootChange { root, home };
    let changed = match lex(text) {
        Ok(script) => change.is_in(&script),
        Err(_) => change.is_in_unlexed(text),
    };
    changed.then(|| {
        ContainerBashRefusal::new(
            "the workspace root itself cannot be deleted, moved, or given other rights",
            "workspace_path_outside_root",
            root,
        )
    })
}

/// Broad listings of the workspace root are replaced by bounded ones, which a
/// relaxed command would skip.
fn is_rewritten(text: &str, root: &Path) -> bool {
    let stripped = crate::tools::bash::strip_workspace_root_cd_prefix(text, root);
    let text = stripped
        .as_ref()
        .map_or(text, |stripped| stripped.normalized_command.as_str());
    crate::tools::bash::normalize_inspect_command(text, root).is_some()
}

/// The answer the Bash tool uses. A decision counts only for the exact text it
/// was made for; every other caller keeps the checks that never relax.
pub(crate) fn answer_in_tool(text: &str, passed: Option<&BashDecision>, root: &Path) -> BashAnswer {
    if !super::is_container() {
        return BashAnswer::UNDECIDED;
    }
    if let Some(decision) = passed
        && decision.judged == text
    {
        return decision.answer.clone();
    }
    let snapshot = super::snapshot();
    let home = snapshot.as_ref().map(|snapshot| snapshot.home.as_path());
    always_refused(text, root, home).map_or(BashAnswer::UNDECIDED, BashAnswer::Refused)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn installed(root: &Path) -> super::super::ScopeGuard {
        super::super::install_for_test(
            true,
            root,
            Path::new("/root"),
            Path::new("/root/state"),
            None,
            Path::new("/tmp/commandagent-scope-canary"),
        )
    }

    /// Parts of the comparison read the scope of the thread, so another
    /// snapshot, or none on the thread, relaxes nothing.
    #[test]
    fn a_snapshot_that_is_not_the_one_of_the_thread_relaxes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let _guard = installed(root);
        let own = super::super::snapshot().unwrap();
        let other = RecordSnapshot::clone(&own);
        let answer = |snapshot| {
            let context = BashDecisionContext {
                root,
                snapshot,
                allowed_read_dirs: &[],
                relaxation_allowed: true,
            };
            decide_bash_access("ls /opt", &context).answer
        };
        let not_readable = BashAnswer::NotReadable {
            relaxation_possible: true,
        };
        assert_eq!(answer(Some(&own)), BashAnswer::Relaxed);
        assert_eq!(answer(Some(&other)), not_readable);
        assert_eq!(answer(None), not_readable);
        std::thread::scope(|scope| {
            let on_another_thread = scope.spawn(|| answer(Some(&own))).join().unwrap();
            assert_eq!(on_another_thread, not_readable);
        });
    }
}
