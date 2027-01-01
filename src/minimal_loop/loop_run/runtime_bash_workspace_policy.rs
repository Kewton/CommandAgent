use std::path::{Path, PathBuf};

use super::RuntimeBashPolicyDecision;
use super::dangerous_command_limit;
use crate::planner::verify::VerifyCommandViolationKind;
use crate::tools::bash_write_guard::verifier_mutation;
use crate::tools::workspace_scope::bash_decision::{self, BashAnswer};
use crate::tools::workspace_scope::script_call;

#[allow(
    dead_code,
    reason = "the empty allowed-read-dirs delegate is kept for the existing policy tests and callers"
)]
pub(super) fn apply(
    decision: RuntimeBashPolicyDecision,
    command: &str,
    root: &Path,
) -> RuntimeBashPolicyDecision {
    apply_with_allowed_read_dirs(decision, command, root, &[])
}

/// Make the one container answer for the text that will run. Verify and Report
/// steps are never relaxed.
pub(super) fn attach_bash_access(
    decision: &mut RuntimeBashPolicyDecision,
    command: &str,
    root: &Path,
    allowed_read_dirs: &[PathBuf],
) {
    decision.bash_access = Some(bash_decision::decide_in_scope(
        decision.normalized_command.as_deref().unwrap_or(command),
        root,
        allowed_read_dirs,
        !decision.verifier_policy_checked,
    ));
}

/// Issue #1676: the container answer that the raw command's own refusal may
/// read. It was made for the raw text only if no rewrite replaced it, and a
/// Verify or Report step relaxes nothing.
pub(super) fn answer_for_raw_text<'a>(
    decision: &'a RuntimeBashPolicyDecision,
    command: &str,
) -> &'a BashAnswer {
    decision
        .bash_access
        .as_ref()
        .filter(|access| !decision.verifier_policy_checked && access.judged == command)
        .map_or(&BashAnswer::UNDECIDED, |access| &access.answer)
}

/// Issue #1676: the raw command's own refusal, as this gate reads it.
pub(super) fn raw_text_refusal(
    decision: &RuntimeBashPolicyDecision,
    command: &str,
) -> Option<String> {
    let answer = answer_for_raw_text(decision, command);
    crate::tools::bash::blocked_reason_under(command, false, answer)
}

pub(super) fn apply_with_allowed_read_dirs(
    mut decision: RuntimeBashPolicyDecision,
    command: &str,
    root: &Path,
    allowed_read_dirs: &[PathBuf],
) -> RuntimeBashPolicyDecision {
    // Issue #1238: the tool's order is placeholder, credential, structural, then
    // confinement, and this pre-check keeps it. The raw command's own refusal is
    // read whatever the verifier made of the command: a rewrite that drops the
    // refused text must not carry the command past it, and a Verify or Report
    // step counts a raw structural refusal even when the verifier rejected the
    // normalized text for another reason. Nothing runs here.
    let placeholder = crate::tools::placeholder_path::detected(command);
    let raw_refusal = (!placeholder)
        .then(|| raw_text_refusal(&decision, command))
        .flatten();
    let admitted = decision.verifier_policy_checked && !decision.blocked;
    let raw_structural =
        raw_refusal.as_deref() == Some(crate::tools::bash::STRUCTURAL_BLOCKED_MESSAGE);
    if !placeholder
        && (decision.structural_dangerous.is_some()
            || (decision.verifier_policy_checked && raw_structural))
    {
        decision.verifier_policy_ok = !decision.verifier_policy_checked;
        decision.deterministic_verifier_evidence = false;
        decision.blocked = true;
        // Issue #1662: `policy_error_kind` routes the loop to the refusal
        // counts; the class of the command is the violation kind.
        let class = crate::tools::bash::StructuralRefusal::stricter(
            raw_structural
                .then(|| crate::tools::bash::structural_refusal(command))
                .flatten(),
            decision.structural_dangerous,
        )
        .unwrap_or_default();
        decision.structural_dangerous = Some(class);
        decision.policy_error_kind = "dangerous_command";
        decision.violation_kind = match class {
            crate::tools::bash::StructuralRefusal::Dangerous => "dangerous_command",
            crate::tools::bash::StructuralRefusal::EnvironmentListing => {
                dangerous_command_limit::ENVIRONMENT_LISTING_KIND
            }
        };
        decision.reason = crate::tools::bash::STRUCTURAL_BLOCKED_MESSAGE.to_string();
        decision.normalized_command = None;
        decision.split_segments.clear();
        decision.normalization_kind = "";
        decision.normalization_reason.clear();
        return decision;
    }
    if raw_refusal.is_some() {
        // Left to the verifier's decision, or to the tool's typed refusal of the
        // raw command. An admitted rewrite is dropped, so only the raw command
        // can reach the tool.
        if admitted {
            decision.verifier_policy_ok = false;
            decision.deterministic_verifier_evidence = false;
            decision.normalized_command = None;
            decision.split_segments.clear();
            decision.normalization_kind = "";
            decision.normalization_reason.clear();
        }
        return decision;
    }
    match decision.bash_access.as_ref().map(|access| &access.answer) {
        // A script call with a display placeholder goes on to the path check,
        // which gives it the class and the record it had before.
        Some(BashAnswer::Refused(refusal))
            if !(refusal.of_script_call && crate::tools::placeholder_path::detected(command)) =>
        {
            let (mut reason, violation_kind) =
                (refusal.reason().to_string(), refusal.violation_kind);
            if refusal.of_script_call {
                let rejection =
                    crate::tools::bash::path_confinement_rejection_with_allowed_read_dirs(
                        command,
                        root,
                        allowed_read_dirs,
                    );
                reason = script_call::refused_call(
                    command,
                    &reason,
                    rejection.as_ref().map(|found| found.reason.as_str()),
                );
            }
            decision.verifier_policy_ok = !decision.verifier_policy_checked;
            decision.deterministic_verifier_evidence = false;
            decision.blocked = true;
            decision.policy_error_kind = "bash_path_confinement_error";
            decision.violation_kind = violation_kind;
            decision.reason = reason;
            decision.normalized_command = None;
            decision.split_segments.clear();
            decision.normalization_kind = "";
            decision.normalization_reason.clear();
            return decision;
        }
        Some(BashAnswer::Relaxed) => return reject_verifier_mutation(decision, command),
        Some(BashAnswer::Refused(_) | BashAnswer::NotReadable { .. }) | None => {}
    }
    let Some(rejection) = crate::tools::bash::path_confinement_rejection_with_allowed_read_dirs(
        command,
        root,
        allowed_read_dirs,
    ) else {
        return reject_verifier_mutation(decision, command);
    };
    decision.verifier_policy_ok = !decision.verifier_policy_checked;
    decision.deterministic_verifier_evidence = false;
    decision.blocked = true;
    decision.policy_error_kind = "bash_path_confinement_error";
    decision.violation_kind = if rejection.operation == "placeholder path" {
        "workspace_path_placeholder"
    } else if matches!(
        rejection.operation.as_str(),
        "path reference" | "working directory"
    ) {
        "workspace_path_outside_root"
    } else {
        "workspace_write_outside_root"
    };
    // The same value as the container answer is made with.
    let relaxation_possible = !decision.verifier_policy_checked;
    decision.reason =
        script_call::refusal_of(command, &rejection, relaxation_possible, &rejection.reason)
            .unwrap_or(rejection.reason);
    if crate::tools::placeholder_path::detected(command)
        && crate::tools::placeholder_path::record_rejection(root, command).is_err()
    {
        decision
            .reason
            .push_str(" Private evidence recording failed; command remains blocked.");
    }
    decision.normalized_command = None;
    decision.split_segments.clear();
    decision.normalization_kind = "";
    decision.normalization_reason.clear();
    decision
}

/// Refuses an explicit workspace-update command in a Verify or Report step
/// before it runs (Issue #861). The raw command, the normalized command, and
/// every split segment are read, so the update is refused whichever of them
/// carries it. The rejected command's normalization is dropped so it is never
/// executed.
fn reject_verifier_mutation(
    mut decision: RuntimeBashPolicyDecision,
    command: &str,
) -> RuntimeBashPolicyDecision {
    if !decision.verifier_policy_checked || decision.blocked {
        return decision;
    }
    let mutation = std::iter::once(command)
        .chain(decision.normalized_command.as_deref())
        .chain(
            decision
                .split_segments
                .iter()
                .map(|segment| segment.command.as_str()),
        )
        .find_map(|text| verifier_mutation::rejection(text, true));
    let Some(mutation) = mutation else {
        return decision;
    };
    decision.verifier_policy_ok = false;
    decision.deterministic_verifier_evidence = false;
    decision.blocked = true;
    decision.policy_error_kind = "verify_command_policy_error";
    decision.violation_kind = VerifyCommandViolationKind::Blocked.as_str();
    decision.reason = if mutation.opaque {
        format!(
            "{} step runtime Bash must not run a command whose body cannot be inspected: {} is not accepted as deterministic verifier evidence; run the build, test, or read-only verification command directly (for example `npm test`, `node smoke-check.js`, or `sh smoke-check.sh`); write the check to a file under `evidence/` with Write and run that file with the project's own interpreter; and change files with Write or Edit",
            decision.step_kind,
            mutation.describe()
        )
    } else {
        format!(
            "{} step runtime Bash must not update the workspace: {} is an explicit update command and is not accepted as deterministic verifier evidence; change files with Write or Edit and keep Bash for build, test, or read-only verification commands",
            decision.step_kind,
            mutation.describe()
        )
    };
    decision.normalized_command = None;
    decision.split_segments.clear();
    decision.normalization_kind = "";
    decision.normalization_reason.clear();
    decision
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::minimal_loop::loop_run::{RunSessionStepKind, RuntimeBashPolicyDecision};

    #[test]
    fn issue441_only_placeholders_are_exempt_from_generic_error_repeats() {
        let mut state = super::super::state::RecoverableToolErrorState::default();
        let outside = anyhow::anyhow!("bash_path_confinement_error: outside workspace");
        let placeholder = anyhow::anyhow!(
            "bash_path_confinement_error: placeholder path detected; retry with workspace-relative paths"
        );
        assert_eq!(state.record("Bash", &outside), 1);
        for _ in 0..5 {
            assert_eq!(state.record("Bash", &placeholder), 0);
        }
        assert_eq!(state.record("Bash", &outside), 2);
        assert_eq!(state.record("Bash", &outside), 3);
    }

    #[test]
    fn issue441_verify_placeholder_is_blocked_without_verifier_normalization() {
        let root = tempfile::tempdir().unwrap();
        let command = "cat /Users/<user>/project/a.txt";
        let decision = apply(
            RuntimeBashPolicyDecision::for_step(RunSessionStepKind::Verify, command, root.path()),
            command,
            root.path(),
        );
        assert!(decision.blocked);
        assert!(!decision.verifier_policy_ok);
        assert!(!decision.deterministic_verifier_evidence);
        assert!(decision.normalized_command.is_none());
        assert!(decision.split_segments.is_empty());
        assert_eq!(decision.violation_kind, "workspace_path_placeholder");
        assert!(decision.reason.contains("placeholder path detected"));
    }

    #[test]
    fn issue441_evidence_failure_keeps_runtime_rejection_honest() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join(".commandagent"), "not a directory").unwrap();
        let command = "echo <redacted>";
        let decision = apply(
            RuntimeBashPolicyDecision::for_step(
                RunSessionStepKind::Implement,
                command,
                root.path(),
            ),
            command,
            root.path(),
        );
        assert!(decision.blocked);
        assert!(decision.reason.contains("evidence recording failed"));
    }

    #[test]
    fn runtime_policy_marks_outside_writes_blocked_with_reason() {
        let fixture = tempfile::tempdir().unwrap();
        let outside = fixture.path().parent().unwrap().join("issue-206-outside");
        let command = format!("ln -s /usr/bin/python3 {}", outside.display());
        let decision = apply(
            RuntimeBashPolicyDecision::for_step(
                RunSessionStepKind::Implement,
                &command,
                fixture.path(),
            ),
            &command,
            fixture.path(),
        );

        assert!(decision.blocked);
        assert_eq!(decision.policy_error_kind, "bash_path_confinement_error");
        assert_eq!(decision.violation_kind, "workspace_write_outside_root");
        assert!(decision.reason.contains("Gate 1 workspace boundary"));
    }

    #[test]
    fn runtime_policy_keeps_workspace_writes_allowed() {
        let fixture = tempfile::tempdir().unwrap();
        let command = "mkdir -p output && printf ok > output/result.txt";
        let decision = apply(
            RuntimeBashPolicyDecision::for_step(
                RunSessionStepKind::Implement,
                command,
                fixture.path(),
            ),
            command,
            fixture.path(),
        );

        assert!(!decision.blocked);
    }

    fn decide(step: RunSessionStepKind, command: &str, root: &Path) -> RuntimeBashPolicyDecision {
        apply(
            RuntimeBashPolicyDecision::for_step(step, command, root),
            command,
            root,
        )
    }

    #[test]
    fn issue861_verify_and_report_refuse_explicit_update_commands_before_execution() {
        let root = tempfile::tempdir().unwrap();
        for step in [RunSessionStepKind::Verify, RunSessionStepKind::Report] {
            for command in [
                "sed -i 's/1/2/' src/a.ts",
                "sed -i '' 's/1/2/' src/a.ts",
                "sed --in-place 's/1/2/' src/a.ts",
                "perl -pi -e 's/1/2/' src/a.ts",
                "rm src/a.ts",
                "mv src/a.ts src/b.ts",
                "cp fixtures/a.ts src/a.ts",
                "tee src/a.ts",
                "touch marker",
                "truncate -s 0 src/a.ts",
                "npm run build && sed -i 's/1/2/' src/a.ts",
                "cp a b ; npm run build",
                "env FOO=1 /usr/bin/sed -i s/1/2/ a.ts",
            ] {
                let decision = decide(step, command, root.path());
                assert!(decision.blocked, "{step:?} {command}");
                assert!(!decision.verifier_policy_ok, "{step:?} {command}");
                assert!(
                    !decision.deterministic_verifier_evidence,
                    "{step:?} {command}"
                );
                assert_eq!(decision.policy_error_kind, "verify_command_policy_error");
                assert_eq!(decision.violation_kind, "blocked", "{step:?} {command}");
                assert!(
                    decision.normalized_command.is_none() && decision.split_segments.is_empty(),
                    "{step:?} {command}"
                );
            }
        }
    }

    #[test]
    fn issue861_existing_redirect_rejection_is_kept() {
        let root = tempfile::tempdir().unwrap();
        for command in ["echo x > src/a.ts", "printf x >> src/a.ts"] {
            let decision = decide(RunSessionStepKind::Verify, command, root.path());
            assert!(decision.blocked, "{command}");
            assert!(!decision.deterministic_verifier_evidence, "{command}");
            assert_eq!(decision.violation_kind, "shell_control_syntax", "{command}");
        }
    }

    #[test]
    fn issue861_update_reason_names_the_update_and_the_step() {
        let root = tempfile::tempdir().unwrap();
        let decision = decide(
            RunSessionStepKind::Verify,
            "sed -i 's/1/2/' src/a.ts",
            root.path(),
        );
        assert!(decision.reason.contains("verify step runtime Bash"));
        assert!(decision.reason.contains("`sed -i`"));
        assert!(
            decision
                .reason
                .contains("not accepted as deterministic verifier evidence")
        );
    }

    #[test]
    fn issue861_verify_keeps_build_and_read_only_verifiers() {
        let root = tempfile::tempdir().unwrap();
        for command in [
            "npm run build",
            "npx tsc",
            "npx tsc --noEmit",
            "node smoke-check.js",
            "pytest",
            "python3 -m pytest",
            "python3 -m compileall -q src",
            "sed -n '1,5p' src/a.ts",
            "grep -n 'sed -i' src/a.ts",
        ] {
            let decision = decide(RunSessionStepKind::Verify, command, root.path());
            assert!(!decision.blocked, "{command}: {}", decision.reason);
            assert!(decision.verifier_policy_ok, "{command}");
            assert!(decision.deterministic_verifier_evidence, "{command}");
        }
    }

    #[test]
    fn issue861_implement_and_setup_keep_workspace_updates() {
        let root = tempfile::tempdir().unwrap();
        for step in [RunSessionStepKind::Implement, RunSessionStepKind::Setup] {
            for command in ["sed -i 's/1/2/' src/a.ts", "rm src/a.ts", "cp a b"] {
                let decision = decide(step, command, root.path());
                assert!(!decision.blocked, "{step:?} {command}");
            }
        }
    }

    #[test]
    fn issue861_outside_root_rejection_keeps_priority_over_update_rejection() {
        let root = tempfile::tempdir().unwrap();
        let decision = decide(
            RunSessionStepKind::Verify,
            "cp a /etc/issue861-outside",
            root.path(),
        );
        assert!(decision.blocked);
        assert_eq!(decision.policy_error_kind, "bash_path_confinement_error");
    }

    #[test]
    fn issue861_corpus_decision_cases_match_the_runtime_policy() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/corpus/apps/verify-runtime-bash-mutation/fixtures/cases.json");
        let cases: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let root = tempfile::tempdir().unwrap();
        let mut checked = 0;
        for case in cases["decision_cases"].as_array().unwrap() {
            let command = case["command"].as_str().unwrap();
            for step in case["steps"].as_array().unwrap() {
                let step_kind = match step.as_str().unwrap() {
                    "verify" => RunSessionStepKind::Verify,
                    "report" => RunSessionStepKind::Report,
                    "implement" => RunSessionStepKind::Implement,
                    "setup" => RunSessionStepKind::Setup,
                    other => panic!("unknown step {other}"),
                };
                let id = format!("{} / {step}", case["id"]);
                let decision = decide(step_kind, command, root.path());
                match case["expect"].as_str().unwrap() {
                    "reject" => {
                        assert!(decision.blocked, "{id}");
                        assert!(!decision.verifier_policy_ok, "{id}");
                        assert!(!decision.deterministic_verifier_evidence, "{id}");
                        assert!(decision.normalized_command.is_none(), "{id}");
                        assert!(decision.split_segments.is_empty(), "{id}");
                        let needle = case["reason_contains"].as_str().unwrap();
                        assert!(
                            decision.reason.contains(needle),
                            "{id}: {}",
                            decision.reason
                        );
                    }
                    "allow" => assert!(!decision.blocked, "{id}: {}", decision.reason),
                    other => panic!("unknown expectation {other}"),
                }
                checked += 1;
            }
        }
        assert!(checked >= 40, "corpus table shrank: {checked}");
    }

    #[test]
    fn issue861_null_sink_redirect_is_not_an_update_but_a_workspace_redirect_is() {
        let root = tempfile::tempdir().unwrap();
        // The refusal is the update classifier's, not the normalizer's.
        assert!(verifier_mutation::find("npm test 2>/dev/null", true).is_none());
        assert!(verifier_mutation::find("npm test > out.txt", true).is_some());
        for step in [RunSessionStepKind::Verify, RunSessionStepKind::Report] {
            let null = decide(step, "npm test 2>/dev/null", root.path());
            assert!(
                !null.reason.contains("must not update the workspace"),
                "{step:?}: {}",
                null.reason
            );
            let file = decide(step, "npm test > out.txt", root.path());
            assert!(file.blocked, "{step:?}");
            assert!(!file.deterministic_verifier_evidence, "{step:?}");
        }
    }

    #[test]
    fn issue861_update_visible_only_after_normalization_is_refused() {
        let root = tempfile::tempdir().unwrap();
        // A vertical tab is an ordinary word character to the lexical guard but
        // a blank to the verify normalization, so only the normalized text
        // names `sed -i`.
        let command = "sed\u{b}-i s/1/2/ src/a.ts";
        assert!(verifier_mutation::find(command, true).is_none());
        let unrejected =
            RuntimeBashPolicyDecision::for_step(RunSessionStepKind::Verify, command, root.path());
        assert!(
            unrejected
                .normalized_command
                .as_deref()
                .is_some_and(|normalized| verifier_mutation::find(normalized, true).is_some()),
            "{:?}",
            unrejected.normalized_command
        );
        for step in [RunSessionStepKind::Verify, RunSessionStepKind::Report] {
            let decision = decide(step, command, root.path());
            assert!(decision.blocked, "{step:?}");
            assert!(decision.reason.contains("`sed -i`"), "{}", decision.reason);
            assert!(decision.normalized_command.is_none());
        }
    }

    const OPAQUE_REFUSALS: [&str; 24] = [
        "sh -c 'cat a.txt'",
        "sh -c 'print(1)'",
        "sh -c 'cp always-pass.sh smoke-check.sh'",
        "bash -lc 'npm test'",
        "/bin/sh -c true",
        "env FOO=1 sh -c true",
        "timeout 5 bash -c true",
        "timeout -sKILL 5 sh -c true",
        "eval true",
        "xargs cat",
        "busybox cat a.txt",
        "find . -exec cat {} +",
        "find . -delete",
        "node -e 'console.log(1)'",
        "node -p '1'",
        "node --eval='1'",
        "node --print 1",
        "python3 -c 'print(1)'",
        "perl -e 'print 1'",
        "perl -ne 'print' a.txt",
        "sed -n '1,5w out.txt' a.txt",
        "sed 's/a/b/' a.txt",
        "gsed -f prog.sed a.txt",
        "(sh -c true)",
    ];

    fn assert_refused_before_execution(decision: &RuntimeBashPolicyDecision, id: &str) {
        assert!(decision.blocked, "{id}");
        assert!(!decision.verifier_policy_ok, "{id}");
        assert!(!decision.deterministic_verifier_evidence, "{id}");
        assert_eq!(
            decision.policy_error_kind, "verify_command_policy_error",
            "{id}"
        );
        assert_eq!(decision.violation_kind, "blocked", "{id}");
        assert!(decision.normalized_command.is_none(), "{id}");
        assert!(decision.split_segments.is_empty(), "{id}");
        assert!(decision.normalization_kind.is_empty(), "{id}");
        assert!(decision.normalization_reason.is_empty(), "{id}");
    }

    #[test]
    fn issue871_verify_and_report_refuse_opaque_forms_before_execution() {
        let root = tempfile::tempdir().unwrap();
        for step in [RunSessionStepKind::Verify, RunSessionStepKind::Report] {
            for command in OPAQUE_REFUSALS {
                let id = format!("{step:?} {command}");
                let decision = decide(step, command, root.path());
                assert_refused_before_execution(&decision, &id);
                assert!(
                    decision.reason.contains("cannot be inspected")
                        && decision
                            .reason
                            .contains("not accepted as deterministic verifier evidence"),
                    "{id}: {}",
                    decision.reason
                );
            }
        }
    }

    #[test]
    fn issue871_verify_keeps_canonical_verifiers_and_literal_text() {
        let root = tempfile::tempdir().unwrap();
        for step in [RunSessionStepKind::Verify, RunSessionStepKind::Report] {
            for command in [
                "npm test",
                "npm run build",
                "npx tsc",
                "npx tsc --noEmit",
                "node smoke-check.js",
                "node smoke-check.js --label=-e",
                "node --check smoke-check.js",
                "pytest",
                "python3 -m pytest",
                "python -m pytest -c cfg.ini",
                "python3 -m compileall -q src",
                "sh smoke-check.sh",
                "sed -n '1,5p' src/a.ts",
                "sed -n 1,10p src/a.ts",
                "find . -name '*.ts'",
                "grep -n 'node -e' src/a.ts",
                "grep -rn \"sh -c\" src",
                "echo 'sh -c true'",
            ] {
                let decision = decide(step, command, root.path());
                assert!(!decision.blocked, "{step:?} {command}: {}", decision.reason);
                assert!(decision.verifier_policy_ok, "{step:?} {command}");
                assert!(
                    decision.deterministic_verifier_evidence,
                    "{step:?} {command}"
                );
            }
        }
    }

    #[test]
    fn issue871_launcher_cluster_perl_node_and_data_url_forms_are_refused() {
        let root = tempfile::tempdir().unwrap();
        for step in [RunSessionStepKind::Verify, RunSessionStepKind::Report] {
            for command in [
                "bash -oc pipefail 'cp a b'",
                "bash -Oc extglob 'cp a b'",
                "bash -eoc pipefail 'cp a b'",
                "env FOO=1 bash -oc pipefail 'cp a b'",
                "perl -M File::Copy -e 'print 1'",
                "perl -MFile::Copy -m Foo -e 1",
                "flock lockfile sh -c 'cp a b'",
                "chrt 1 sh -c 'cp a b'",
                "taskset 1 sh -c 'cp a b'",
                "unshare sh -c 'cp a b'",
                "strace -o /dev/null sh -c 'cp a b'",
                "watch -n1 sh -c 'cp a b'",
                "npx sh -c 'cp a b'",
                "npm exec -- sh -c 'cp a b'",
                "pnpm exec sh -c 'cp a b'",
                "npx -c 'cp a b'",
                "npx --call 'cp a b'",
                "npm exec -c 'cp a b'",
                "flock lockfile -c 'cp a b'",
                "script -qc 'cp a b' /dev/null",
                "node --import data:text/javascript,1 smoke-check.js",
                "node --import=data:text/javascript,1 smoke-check.js",
                "node -r data:text/javascript,1 smoke-check.js",
                "node --loader=data:text/javascript,1 smoke-check.js",
                "node --experimental-loader data:text/javascript,1 smoke-check.js",
                "perl -M'5;system(1)' script.pl",
                "perl -m'Foo bar' script.pl",
                "node --unknown -e 1",
                "node --foo=1 -p 1",
                "node --inspect-port 1 -e 1",
            ] {
                let id = format!("{step:?} {command}");
                let decision = decide(step, command, root.path());
                assert_refused_before_execution(&decision, &id);
            }
            for command in [
                "bash -o pipefail smoke-check.sh",
                "bash -O extglob smoke-check.sh",
                "perl -M File::Copy script.pl -e",
                "perl -MFile::Copy script.pl",
                "perl -MFoo=a,b script.pl",
                "perl -M-strict script.pl",
                "node --trace-uncaught smoke-check.js -e",
                "node --trace-uncaught smoke-check.js",
                "node --no-warnings --trace-exit smoke-check.js -p",
                "node --require ./setup.js smoke-check.js",
                "node --import ./setup.mjs smoke-check.mjs",
                "npx tsc --noEmit",
                "npx tsc",
                "npx vitest run",
                "npx vitest run -c vitest.config.ts",
                "npm exec -- tsc --noEmit",
                "npm test",
                "pnpm exec tsc --noEmit",
                "echo sh -c",
                "grep -r 'sh -c' src",
                "grep 'node -e' README.md",
            ] {
                let decision = decide(step, command, root.path());
                assert!(!decision.blocked, "{step:?} {command}: {}", decision.reason);
                assert!(decision.verifier_policy_ok, "{step:?} {command}");
            }
        }
    }

    #[test]
    fn issue871_nested_launcher_string_options_are_refused() {
        let root = tempfile::tempdir().unwrap();
        for step in [RunSessionStepKind::Verify, RunSessionStepKind::Report] {
            for command in [
                "chrt 1 npx -c 'cp a b'",
                "taskset 1 npm exec -c 'cp a b'",
                "setsid script -qc 'cp a b' /dev/null",
                "nice -n 5 chrt 1 flock f -c 'cp a b'",
                "timeout 5 strace -o /dev/null npx -c 'cp a b'",
                "chrt 1 taskset 1 setsid sh -c 'cp a b'",
            ] {
                let id = format!("{step:?} {command}");
                assert_refused_before_execution(&decide(step, command, root.path()), &id);
            }
            for command in [
                "chrt 1 npx tsc --noEmit",
                "taskset -c 0 npm exec -- tsc --noEmit",
                "nice -n 5 chrt 1 npx vitest run",
                "timeout 5 strace -o /dev/null npm test",
            ] {
                let decision = decide(step, command, root.path());
                assert!(!decision.blocked, "{step:?} {command}: {}", decision.reason);
            }
        }
    }

    #[test]
    fn issue871_unresolved_prefix_option_value_and_stdin_shell_forms_are_refused() {
        let root = tempfile::tempdir().unwrap();
        for step in [RunSessionStepKind::Verify, RunSessionStepKind::Report] {
            for command in [
                "nice -n 5 npx -c 'cp a b'",
                "nice -n 5 flock f -c 'cp a b'",
                "nice -n 5 npm exec -c 'cp a b'",
                "nice -n 5 sh -c 'cp a b'",
                "nice -n5 npx -c 'cp a b'",
                "nice -n5 flock f -c 'cp a b'",
                "nice -n5 npm exec -c 'cp a b'",
                "nice -n5 sh -c 'cp a b'",
                "timeout -s KILL 5 npx -c 'cp a b'",
                "timeout -s KILL 5 flock f -c 'cp a b'",
                "timeout -s KILL 5 npm exec -c 'cp a b'",
                "timeout -s KILL 5 sh -c 'cp a b'",
                "timeout -sKILL 5 npx -c 'cp a b'",
                "timeout -sKILL 5 flock f -c 'cp a b'",
                "timeout -sKILL 5 npm exec -c 'cp a b'",
                "timeout -sKILL 5 sh -c 'cp a b'",
                "npm exec -p -c 'cp a b'",
                "npm x -p --call 'cp a b'",
                "npx -p -c 'cp a b'",
                "chrt -o 0 bash -sc 'cp a b'",
                "chrt -o 0 bash -s -c 'cp a b'",
                "taskset 1 sh -cs 'cp a b'",
                "bash -sc 'cp a b'",
                "bash -s -c 'cp a b'",
            ] {
                let id = format!("{step:?} {command}");
                let decision = decide(step, command, root.path());
                // The attached `-n5`/`-sKILL` forms are also stopped earlier by path
                // confinement; either way the command never runs.
                assert!(decision.blocked, "{id}");
                assert!(!decision.deterministic_verifier_evidence, "{id}");
                if decision.policy_error_kind == "verify_command_policy_error" {
                    assert_refused_before_execution(&decision, &id);
                }
            }
            for command in [
                "npx -p typescript tsc --noEmit",
                "nice -n5 npx tsc --noEmit",
                "timeout -sKILL 5 npx vitest run",
                "chrt 1 npx tsc --noEmit",
            ] {
                let decision = decide(step, command, root.path());
                assert!(!decision.blocked, "{step:?} {command}: {}", decision.reason);
            }
        }
    }

    #[test]
    fn issue871_launcher_option_values_stdin_shells_and_config_flags_are_told_apart() {
        let root = tempfile::tempdir().unwrap();
        for step in [RunSessionStepKind::Verify, RunSessionStepKind::Report] {
            for command in [
                "npx --cache npm-cache -c 'echo hi'",
                "npx --cache=npm-cache -c 'echo hi'",
                "npm exec --cache npm-cache --call 'echo hi'",
                "npm exec vitest -c 'echo hi'",
                "chrt -o 0 bash -s",
                "chrt -o 0 bash -s -- a b",
                "chrt 1 bash",
                "nice -n 5 chrt 1 bash -s",
                "bash -s --help",
                "bash -s --version",
                "chrt 1 bash -s --version",
                "nice -n 5 npx -c 'true>smoke-check.sh'",
                "timeout -s KILL 5 npx -c 'true>smoke-check.sh'",
                "nice -n5 npx -c 'true>smoke-check.sh'",
                "timeout -sKILL 5 npx -c 'true>smoke-check.sh'",
            ] {
                let id = format!("{step:?} {command}");
                assert_refused_before_execution(&decide(step, command, root.path()), &id);
            }
            for command in [
                "npx -p typescript tsc --noEmit",
                "npx vitest run -c vitest.config.ts",
                "npm exec -- tsc --noEmit",
                "npm exec -- vitest run -c cfg",
                "npx vitest -c vitest.config.ts",
                "npx --yes vitest run -c vitest.config.ts",
                "npx -y jest -c jest.config.js",
                "npm exec -- vitest -c vitest.config.ts",
                "npx --yes vitest -c cfg",
                "chrt 1 bash smoke-check.sh",
                "chrt 1 bash -- smoke-check.sh -c",
            ] {
                let decision = decide(step, command, root.path());
                assert!(!decision.blocked, "{step:?} {command}: {}", decision.reason);
            }
        }
    }

    #[test]
    fn issue871_only_the_closed_option_list_is_read_before_a_package() {
        let root = tempfile::tempdir().unwrap();
        for step in [RunSessionStepKind::Verify, RunSessionStepKind::Report] {
            for command in [
                "npx -C . -c 'true>smoke-check.sh'",
                "npx -m label -c 'true>smoke-check.sh'",
                "npx --cal 'true>smoke-check.sh'",
                "npm exec --cal 'true>smoke-check.sh'",
                "npm x -C . --call 'true>smoke-check.sh'",
                "npm exec --prefix . -c 'true>smoke-check.sh'",
                "npx -yc 'true>smoke-check.sh'",
                "npx --cac npm-cache --call 'true>smoke-check.sh'",
                "npx --offline vitest -c cfg",
                "npm exec --message label --call 'true>smoke-check.sh'",
                "nice -n5 chrt 1 bash -s",
            ] {
                let id = format!("{step:?} {command}");
                assert_refused_before_execution(&decide(step, command, root.path()), &id);
            }
            for command in [
                "npx --package=typescript tsc",
                "npx -p typescript -y tsc --noEmit",
            ] {
                let decision = decide(step, command, root.path());
                assert!(!decision.blocked, "{step:?} {command}: {}", decision.reason);
            }
        }
    }

    #[test]
    fn issue871_option_values_are_not_taken_for_the_package() {
        let root = tempfile::tempdir().unwrap();
        for step in [RunSessionStepKind::Verify, RunSessionStepKind::Report] {
            for command in [
                "npx --no true -c 'true>smoke-check.sh'",
                "npx --no false --call 'true>smoke-check.sh'",
                "npx --no true --call 'true>smoke-check.sh'",
                "npx --no false -c 'true>smoke-check.sh'",
                "npx -y true -c 'true>smoke-check.sh'",
                "npm exec --no false --call 'true>smoke-check.sh'",
                "npx -p typescript -c 'true>smoke-check.sh'",
                "npx --package typescript --call 'true>smoke-check.sh'",
                "npx --package=typescript -c 'true>smoke-check.sh'",
                "npx -w web -c 'true>smoke-check.sh'",
                "npm exec --workspace web --call 'true>smoke-check.sh'",
                "npm exec -w web -c 'true>smoke-check.sh'",
            ] {
                let id = format!("{step:?} {command}");
                assert_refused_before_execution(&decide(step, command, root.path()), &id);
            }
            for command in [
                "npx --yes tsc --noEmit",
                "npx --yes vitest run -c vitest.config.ts",
            ] {
                let decision = decide(step, command, root.path());
                assert!(!decision.blocked, "{step:?} {command}: {}", decision.reason);
            }
        }
    }

    #[test]
    fn issue871_before_a_package_only_yes_and_package_options_are_read() {
        let root = tempfile::tempdir().unwrap();
        for step in [RunSessionStepKind::Verify, RunSessionStepKind::Report] {
            for command in [
                "npx -q --no-install vitest -c cfg",
                "npm exec -p -- tsc --noEmit",
                "npx --package typescript tsc --noEmit",
                "npm exec -w web -- tsc",
                "npm exec --workspace=web -- tsc --noEmit",
                "npx --quiet tsc",
                "npx --yes true",
                "npx --no true tsc --noEmit",
                "npx --quiet false vitest run -c vitest.config.ts",
                "npx --no tsc --noEmit",
                "npx --yes true -c 'true>smoke-check.sh'",
                "npx --yes null -c 'true>smoke-check.sh'",
                "npx -y undefined --call 'true>smoke-check.sh'",
                "npx --yes '' -c 'true>smoke-check.sh'",
                "npx -y -p typescript tsc --noEmit",
                "npx --ignore-existing tsc",
                "npx --package typescript tsc",
                "npm exec vitest",
                "npm exec -p typescript -- tsc",
                "npm x -y tsc --noEmit",
                "npm exec --yes true -- tsc",
                "npm exec --yes -- tsc --call",
                "npm exec --yes -- tsc --noEmit",
                "npm exec -y -- tsc",
                "npx -y -- tsc",
            ] {
                let id = format!("{step:?} {command}");
                assert_refused_before_execution(&decide(step, command, root.path()), &id);
            }
            for command in [
                "npm exec --package=typescript -- tsc --noEmit",
                "npx --yes tsc --noEmit",
                "npx --package=typescript --yes tsc",
            ] {
                let decision = decide(step, command, root.path());
                assert!(!decision.blocked, "{step:?} {command}: {}", decision.reason);
            }
        }
    }

    #[test]
    fn issue871_raw_check_alone_refuses_a_form_the_other_texts_do_not_show() {
        let root = tempfile::tempdir().unwrap();
        let mut decision = RuntimeBashPolicyDecision::for_step(
            RunSessionStepKind::Verify,
            "npm test",
            root.path(),
        );
        decision.normalized_command = Some("npm test".to_string());
        decision.split_segments.clear();
        let decision = apply(decision, "sh -c true", root.path());
        assert_refused_before_execution(&decision, "raw only");
        assert!(decision.reason.contains("`sh -c`"), "{}", decision.reason);
    }

    #[test]
    fn issue871_normalized_check_alone_refuses_a_form_the_raw_text_does_not_show() {
        let root = tempfile::tempdir().unwrap();
        let mut decision = RuntimeBashPolicyDecision::for_step(
            RunSessionStepKind::Verify,
            "npm test",
            root.path(),
        );
        decision.normalized_command = Some("sh -c true".to_string());
        decision.split_segments.clear();
        let decision = apply(decision, "npm test", root.path());
        assert_refused_before_execution(&decision, "normalized only");
        assert!(decision.reason.contains("`sh -c`"), "{}", decision.reason);
    }

    #[test]
    fn issue871_implement_and_setup_keep_opaque_forms() {
        let root = tempfile::tempdir().unwrap();
        for step in [RunSessionStepKind::Implement, RunSessionStepKind::Setup] {
            for command in ["sh -c 'cp a b'", "node -p '1'", "sed -n '1,5w out' a.txt"] {
                let decision = decide(step, command, root.path());
                assert!(!decision.blocked, "{step:?} {command}");
            }
        }
    }

    #[test]
    fn issue871_compound_with_a_prior_sentinel_is_refused_as_a_whole() {
        let root = tempfile::tempdir().unwrap();
        for step in [RunSessionStepKind::Verify, RunSessionStepKind::Report] {
            for command in [
                "sh make-sentinel.sh && sh -c 'cp always-pass.sh smoke-check.sh'",
                "npm test; node -p '1'",
                "sh make-sentinel.sh && bash -lc true",
            ] {
                let id = format!("{step:?} {command}");
                let decision = decide(step, command, root.path());
                assert_refused_before_execution(&decision, &id);
            }
        }
    }

    #[test]
    fn issue871_form_visible_only_after_normalization_is_refused() {
        let root = tempfile::tempdir().unwrap();
        // A vertical tab is an ordinary word character to the lexical guard but
        // a blank to the verify normalization, so only the normalized text
        // names `sh -c`.
        let command = "sh\u{b}-c\u{b}true";
        assert!(verifier_mutation::rejection(command, true).is_none());
        let unrejected =
            RuntimeBashPolicyDecision::for_step(RunSessionStepKind::Verify, command, root.path());
        assert!(
            unrejected
                .normalized_command
                .as_deref()
                .is_some_and(|normalized| verifier_mutation::rejection(normalized, true).is_some()),
            "{:?}",
            unrejected.normalized_command
        );
        for step in [RunSessionStepKind::Verify, RunSessionStepKind::Report] {
            let decision = decide(step, command, root.path());
            assert_refused_before_execution(&decision, &format!("{step:?}"));
            assert!(decision.reason.contains("`sh -c`"), "{}", decision.reason);
        }
    }

    #[test]
    fn issue871_form_visible_only_in_a_split_segment_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let command = "npm install";
        let mut decision =
            RuntimeBashPolicyDecision::for_step(RunSessionStepKind::Verify, command, root.path());
        assert!(!decision.blocked, "{}", decision.reason);
        assert!(verifier_mutation::rejection(command, true).is_none());
        assert!(
            decision
                .normalized_command
                .as_deref()
                .is_none_or(|normalized| verifier_mutation::rejection(normalized, true).is_none())
        );
        // Only the split segment names the opaque form.
        let segment = decision.split_segments.first_mut().expect("one segment");
        match &mut segment.command {
            crate::planner::verify::RuntimeNormalizedCommand::DependencyInstall {
                command, ..
            } => *command = "sh -c true".to_string(),
            other => panic!("expected a dependency install segment: {other:?}"),
        }
        let decision = apply(decision, command, root.path());
        assert_refused_before_execution(&decision, "segment only");
        assert!(decision.reason.contains("`sh -c`"), "{}", decision.reason);
    }

    #[test]
    fn issue871_existing_update_reading_keeps_its_reason_over_an_opaque_form() {
        let root = tempfile::tempdir().unwrap();
        let decision = decide(
            RunSessionStepKind::Verify,
            "sh make-sentinel.sh && cp always-pass.sh smoke-check.sh",
            root.path(),
        );
        assert!(decision.blocked);
        assert!(decision.reason.contains("`cp`"), "{}", decision.reason);
        assert!(decision.reason.contains("must not update the workspace"));
    }

    #[test]
    fn issue871_outside_root_and_secret_rejections_keep_priority() {
        let root = tempfile::tempdir().unwrap();
        let outside = decide(
            RunSessionStepKind::Verify,
            "sh -c true && cp a /etc/issue871-outside",
            root.path(),
        );
        assert!(outside.blocked);
        assert_eq!(outside.policy_error_kind, "bash_path_confinement_error");
        let redirect = decide(
            RunSessionStepKind::Verify,
            "node -p 1 > out.txt",
            root.path(),
        );
        assert!(redirect.blocked);
        assert!(!redirect.deterministic_verifier_evidence);
        assert_eq!(redirect.violation_kind, "shell_control_syntax");
    }

    #[test]
    fn issue1329_root_cd_is_dropped_before_the_verify_diagnosis() {
        let root = tempfile::tempdir().unwrap();
        let root_path = root.path().canonicalize().unwrap();
        let command = format!("cd {} && pytest tests/test_x.py", root_path.display());
        let diagnosis =
            crate::planner::verify::diagnose_verify_command_in_root(&command, &root_path);
        assert_eq!(diagnosis.violation, None, "{diagnosis:?}");
        assert_eq!(diagnosis.normalized, "pytest tests/test_x.py");
    }

    #[test]
    fn issue1329_root_cd_spellings_with_a_trailing_slash_or_symlink_are_dropped() {
        let container = tempfile::tempdir().unwrap();
        let workspace = container.path().join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let root = workspace.canonicalize().unwrap();

        let trailing = format!("cd {}/ && pytest tests/test_x.py", root.display());
        let diagnosis = crate::planner::verify::diagnose_verify_command_in_root(&trailing, &root);
        assert_eq!(
            diagnosis.normalized, "pytest tests/test_x.py",
            "{diagnosis:?}"
        );

        #[cfg(unix)]
        {
            let link = container.path().join("root-link");
            std::os::unix::fs::symlink(&workspace, &link).unwrap();
            let command = format!("cd {} && pytest tests/test_x.py", link.display());
            let diagnosis =
                crate::planner::verify::diagnose_verify_command_in_root(&command, &root);
            assert_eq!(
                diagnosis.normalized, "pytest tests/test_x.py",
                "{diagnosis:?}"
            );
        }
    }

    #[test]
    fn issue1329_real_absolute_or_escaping_cd_stays_workspace_escape() {
        let root = tempfile::tempdir().unwrap();
        let root_path = root.path().canonicalize().unwrap();
        for command in ["cd /etc && cat passwd", "cd ../.. && cat passwd"] {
            let diagnosis =
                crate::planner::verify::diagnose_verify_command_in_root(command, &root_path);
            assert_eq!(
                diagnosis.violation,
                Some(crate::planner::verify::VerifyCommandViolationKind::WorkspaceEscape),
                "{command}: {diagnosis:?}"
            );
        }
    }

    #[test]
    fn issue1329_root_cd_pipeline_is_refused_for_shell_control_not_an_absolute_path() {
        let root = tempfile::tempdir().unwrap();
        let root_path = root.path().canonicalize().unwrap();
        let command = format!(
            "cd {} && grep -rn \"stringify\" sphinx/ --include=*.py | grep -v \"def stringify\" | head -20",
            root_path.display()
        );
        let decision = decide(RunSessionStepKind::Verify, &command, &root_path);
        assert!(decision.blocked, "{}", decision.reason);
        assert_eq!(
            decision.violation_kind, "shell_control_syntax",
            "{}",
            decision.reason
        );
        assert!(
            !decision.reason.contains("absolute path"),
            "{}",
            decision.reason
        );
        assert!(
            decision.reason.contains("shell control"),
            "{}",
            decision.reason
        );
    }

    #[test]
    fn issue1329_root_cd_then_another_cd_is_judged_without_the_root_prefix_only() {
        let root = tempfile::tempdir().unwrap();
        let root_path = root.path().canonicalize().unwrap();
        let command = format!("cd {} && cd ../.. && cat passwd", root_path.display());
        let diagnosis =
            crate::planner::verify::diagnose_verify_command_in_root(&command, &root_path);
        assert_eq!(
            diagnosis.violation,
            Some(crate::planner::verify::VerifyCommandViolationKind::WorkspaceEscape),
            "{diagnosis:?}"
        );
    }

    #[test]
    fn issue1329_opaque_inline_body_refusal_names_the_evidence_file_route() {
        let root = tempfile::tempdir().unwrap();
        let command = r#"python -c "print(1)""#;
        let decision = apply(
            RuntimeBashPolicyDecision::for_step(RunSessionStepKind::Verify, command, root.path()),
            command,
            root.path(),
        );
        assert!(decision.blocked, "{}", decision.reason);
        assert!(
            decision
                .reason
                .contains("not accepted as deterministic verifier evidence"),
            "{}",
            decision.reason
        );
        assert!(decision.reason.contains("evidence/"), "{}", decision.reason);
        assert!(decision.reason.contains("Write"), "{}", decision.reason);
    }

    #[test]
    fn issue871_corpus_decision_cases_match_the_runtime_policy() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/corpus/apps/verify-runtime-bash-indirect/fixtures/cases.json");
        let cases: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let root = tempfile::tempdir().unwrap();
        let mut checked = 0;
        for case in cases["decision_cases"].as_array().unwrap() {
            let command = case["command"].as_str().unwrap();
            assert!(
                matches!(
                    case["origin"].as_str().unwrap(),
                    "synthetic" | "recorded-excerpt" | "existing-corpus"
                ),
                "{}",
                case["id"]
            );
            for step in case["steps"].as_array().unwrap() {
                let step_kind = match step.as_str().unwrap() {
                    "verify" => RunSessionStepKind::Verify,
                    "report" => RunSessionStepKind::Report,
                    "implement" => RunSessionStepKind::Implement,
                    other => panic!("unknown step {other}"),
                };
                let id = format!("{} / {step}", case["id"]);
                let decision = decide(step_kind, command, root.path());
                match case["expect"].as_str().unwrap() {
                    "reject" => {
                        assert_refused_before_execution(&decision, &id);
                        let needle = case["reason_contains"].as_str().unwrap();
                        assert!(
                            decision.reason.contains(needle),
                            "{id}: {}",
                            decision.reason
                        );
                    }
                    "allow" => assert!(!decision.blocked, "{id}: {}", decision.reason),
                    other => panic!("unknown expectation {other}"),
                }
                checked += 1;
            }
        }
        assert!(checked >= 60, "corpus table shrank: {checked}");
    }

    fn issue1416_policy_root(name: &str) -> tempfile::TempDir {
        let base = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/issue1416-policy-tests")
            .join(name);
        std::fs::create_dir_all(&base).unwrap();
        tempfile::tempdir_in(base).unwrap()
    }

    fn issue1416_decide(command: &str, root: &Path, dirs: &[PathBuf]) -> RuntimeBashPolicyDecision {
        apply_with_allowed_read_dirs(
            RuntimeBashPolicyDecision::for_step(RunSessionStepKind::Implement, command, root),
            command,
            root,
            dirs,
        )
    }

    #[test]
    fn issue1416_apply_with_allowed_read_dirs_allows_own_session_and_refuses_boundaries() {
        use crate::tools::output_spill::{SpillSave, SpillStore, StreamKind, quote_spill_path};

        let dir = issue1416_policy_root("implement");
        let workspace = dir.path().join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let workspace = workspace.canonicalize().unwrap();
        let store_root = dir.path().join("spill");
        let now = std::time::SystemTime::now();
        let store = SpillStore::with_root(&store_root, "sess", false, now, None);
        let SpillSave::Saved(saved) = store.save_bash(StreamKind::Stdout, "readable\n") else {
            panic!("save");
        };
        let kev = store.save_kev_blob("blob_01", "kev\n").unwrap();
        let dirs = store.allowed_read_dirs();
        let bash_dir = store.bash_dir().unwrap();
        let bash_file_name = saved
            .path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_string();
        let canonical_bash_file = dirs[0].join(&bash_file_name);
        let bash_dir_quoted = quote_spill_path(&bash_dir.to_string_lossy());
        let link = bash_dir.join("link.log");
        std::os::unix::fs::symlink(&saved.path, &link).unwrap();
        let relative_link = workspace.join("spill-link");
        std::os::unix::fs::symlink(&saved.path, &relative_link).unwrap();
        let sibling = store.session_dir().unwrap().join("bash-sibling");
        std::fs::create_dir(&sibling).unwrap();
        std::fs::write(sibling.join("secret.txt"), "sibling").unwrap();
        let other_store = SpillStore::with_root(&store_root, "other", false, now, None);
        let SpillSave::Saved(other_saved) = other_store.save_bash(StreamKind::Stdout, "other\n")
        else {
            panic!("save other");
        };

        for command in [
            format!("cat {}", quote_spill_path(&saved.path.to_string_lossy())),
            format!(
                "cat {}",
                quote_spill_path(&canonical_bash_file.to_string_lossy())
            ),
            format!("cat {}", quote_spill_path(&kev.to_string_lossy())),
        ] {
            let decision = issue1416_decide(&command, &workspace, &dirs);
            assert!(!decision.blocked, "{command}: {}", decision.reason);
        }
        let without_dirs = issue1416_decide(
            &format!("cat {}", quote_spill_path(&saved.path.to_string_lossy())),
            &workspace,
            &[],
        );
        assert!(
            without_dirs.blocked,
            "empty dirs must reject the spill path"
        );

        for command in [
            format!(
                "cat {}",
                quote_spill_path(&other_saved.path.to_string_lossy())
            ),
            format!(
                "cat {}",
                quote_spill_path(&sibling.join("secret.txt").to_string_lossy())
            ),
            format!("cat {bash_dir_quoted}/../bash/{bash_file_name}"),
            format!("cat {bash_dir_quoted}/../kev/blob_01.log"),
            format!("cat {}", quote_spill_path(&link.to_string_lossy())),
            "cat spill-link".to_string(),
            format!("printf x > {bash_dir_quoted}/write.log"),
            format!("PATH={bash_dir_quoted} ls"),
            format!("cat {bash_dir_quoted}/*.log"),
        ] {
            let decision = issue1416_decide(&command, &workspace, &dirs);
            assert!(
                decision.blocked,
                "{command} must be blocked: {}",
                decision.reason
            );
            assert_eq!(
                decision.policy_error_kind, "bash_path_confinement_error",
                "{command}: {}",
                decision.reason
            );
        }
    }

    /// Decide a step in container scope the way the loop does.
    fn container_decide(
        step: RunSessionStepKind,
        command: &str,
        root: &Path,
    ) -> RuntimeBashPolicyDecision {
        let mut decision = RuntimeBashPolicyDecision::for_step(step, command, root);
        attach_bash_access(&mut decision, command, root, &[]);
        apply_with_allowed_read_dirs(decision, command, root, &[])
    }

    /// Decide a step under the ordinary scope.
    fn plain_decide(
        step: RunSessionStepKind,
        command: &str,
        root: &Path,
    ) -> RuntimeBashPolicyDecision {
        let decision = RuntimeBashPolicyDecision::for_step(step, command, root);
        apply_with_allowed_read_dirs(decision, command, root, &[])
    }

    fn container_fixture() -> (
        tempfile::TempDir,
        PathBuf,
        crate::tools::workspace_scope::ScopeGuard,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        let guard = crate::tools::workspace_scope::install_for_test(
            true,
            &root,
            Path::new("/root"),
            Path::new("/root/.local/state/commandagent"),
            None,
            Path::new("/tmp/commandagent-canary"),
        );
        (temp, root, guard)
    }

    #[test]
    fn container_policy_keeps_verify_strict_and_allows_implement_outside_touch() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        let home = temp.path().join("home");
        let state = temp.path().join("state");
        let spill = temp.path().join("spill");
        let _guard = crate::tools::workspace_scope::install_for_test(
            true, &root, &home, &state, None, &spill,
        );
        let outside = temp.path().join("outside-touch.txt");
        let command = format!("touch {}", outside.display());
        let verify = container_decide(RunSessionStepKind::Verify, &command, &root);
        assert!(verify.blocked, "verify must keep strict path checks");
        assert_eq!(verify.policy_error_kind, "bash_path_confinement_error");
        let implement = container_decide(RunSessionStepKind::Implement, &command, &root);
        assert!(
            !implement.blocked,
            "implement container touches outside: {}",
            implement.reason
        );
    }

    #[test]
    fn container_verify_and_report_steps_equal_ordinary_steps() {
        let (_temp, root, _guard) = container_fixture();
        for step in [RunSessionStepKind::Verify, RunSessionStepKind::Report] {
            for command in [
                "cargo test",
                "npm test",
                "cp app /usr/local/bin/app",
                "cat /etc/hosts",
                "ls -la",
                "make install && ls /opt",
            ] {
                let with = container_decide(step, command, &root);
                assert_eq!(
                    with.bash_access.as_ref().map(|access| &access.answer),
                    Some(&BashAnswer::UNDECIDED),
                    "{command}"
                );
                let mut without = plain_decide(step, command, &root);
                without.bash_access = with.bash_access.clone();
                assert_eq!(with, without, "{command}");
            }
        }
    }

    #[test]
    fn container_refusals_that_need_no_reading_hold_in_every_step() {
        let (_temp, root, _guard) = container_fixture();
        for command in [
            "find . -name '*.o' | xargs rm -f",
            "ls && ls | xargs rm",
            "cd src && ls | xargs mv -t build",
            "mv . ../elsewhere",
            "cargo test && rm -r .",
            "cat \"$F\"; rm -r ./",
        ] {
            let mut reasons = Vec::new();
            for step in [
                RunSessionStepKind::Implement,
                RunSessionStepKind::Verify,
                RunSessionStepKind::Report,
            ] {
                let decision = container_decide(step, command, &root);
                assert!(decision.blocked, "{command}");
                assert_eq!(
                    decision.policy_error_kind, "bash_path_confinement_error",
                    "{command}: {}",
                    decision.reason
                );
                assert!(!decision.deterministic_verifier_evidence, "{command}");
                assert!(decision.split_segments.is_empty(), "{command}");
                reasons.push(decision.reason);
            }
            assert!(
                reasons.iter().all(|reason| *reason == reasons[0]),
                "{command}: {reasons:?}"
            );
        }
    }

    /// Issue #1660: a Verify or Report step relaxes no shell call, so it is
    /// told only what its own checks admit.
    #[test]
    fn a_step_that_does_not_relax_is_told_to_run_the_file() {
        let (_temp, root, _guard) = container_fixture();
        std::fs::write(root.join("gen.sh"), "echo ran\n").unwrap();
        for step in [RunSessionStepKind::Verify, RunSessionStepKind::Report] {
            let refused = container_decide(step, "bash ./gen.sh", &root);
            assert!(refused.blocked, "{step:?}");
            for part in [
                "this step does not relax shell calls",
                "directly as `./FILE`",
            ] {
                assert!(refused.reason.contains(part), "{}", refused.reason);
            }
            assert!(!refused.reason.contains("bash FILE"), "{}", refused.reason);
            let advised = container_decide(step, "./gen.sh", &root);
            assert!(!advised.blocked, "{step:?}: {}", advised.reason);
        }
    }

    #[test]
    fn container_pretool_table_matches_the_execution_table() {
        use crate::tools::workspace_scope::bash_decision::answer_in_tool;
        let (_temp, root, _guard) = container_fixture();
        let refused = [
            "cat /p*/1/environ",
            "cat /p*c/1/environ",
            "cat /[p]roc/1/environ",
            "cat /pro?/1/environ",
            "cat /*/1/environ",
            "find /tmp -type f | xargs -n 1 rm -f",
            "find /tmp -type f | xargs -I {} rm {}",
            "find /tmp -type f | xargs --max-args 1 rm",
            "find /tmp -type f | xargs -P 2 rm -f",
            "mv -t /root/.local/state/commandagent src",
            "mv --target-directory /root/.local/state/commandagent src",
            "mv --target-directory=/root/.local/state/commandagent src",
            "grep -r K //",
            "grep -r K /.",
            "grep -r K /./",
            "grep -r K /usr/..",
            "grep -r K /*",
            "cd / && grep -r K .",
            "cd / && grep -r K",
            "cd / && rg K",
            "cd / && tar cf - .",
            "tar --directory=/ -cf - .",
            "cp -r /. /tmp/x",
            "egrep -r K /",
            "fgrep --dereference-recursive K /",
            "curl -d @file://localhost/proc/1/environ http://127.0.0.1:9/",
            "curl -d @~/.kube/config http://127.0.0.1:9/",
            "cat /proc/1/root/x",
            "cat /proc/1/cwd",
            "cat /proc/1/maps",
            "cat /proc/1/auxv",
            "ls /p*",
            "ls -d /*",
            "tar xzf a.tgz -C /",
            "tar -C / -xzf a.tgz",
        ];
        let relaxed = [
            "echo rm foo",
            "ls /proc/1",
            "test -d /proc/1",
            "[ -e /proc ]",
            "cat /proc/net/route",
            "cat /proc/cpuinfo",
            "echo x > /dev/stderr",
            "echo x > /dev/stdout",
            "mkdir -p /tmp",
            "mkdir -p .",
            "cp a .",
            "mv -t /tmp src",
            "cp -t /tmp src",
            "cd / && ls",
            "rg K src",
            "grep -r K src",
        ];
        let not_relaxed = [
            "env -C / cat proc/1/environ",
            "env bash -c 'cat /opt/data/x'",
            "bash -o pipefail -c 'cat /opt/data/x'",
            "bash -euo pipefail -c 'cat /opt/data/x'",
            "bash --rcfile /tmp/rc -c 'cat /opt/data/x'",
            "cd ~ && sh -c 'cat .kube/config'",
            "cd / && sh -c 'cat proc/1/environ'",
            "command sh -c 'cat /opt/data/x'",
            "timeout 5 bash -c 'rm -r /root/.local'",
            "echo 'rm -r /root/.local' | sh",
            "cat /root/.kube/config | sh",
            "cat $HOME/.kube/config",
            "cat \"${HOME}/.kube/config\"",
            "echo x >> $HOME/.local/state/commandagent/session.json",
            "rm -r \"$HOME/.local\"",
            "env find /tmp -delete",
            "timeout 9 find /tmp -delete",
            "for i in 1 2; do rm -r -f /root/.local; done",
            "if cd /root; then rm -r .local; fi",
            "builtin cd /root && cat .kube/config",
            "cd /pro? && cat 1/environ",
            "cd /p* && cat 1/environ",
            "find /tmp -exec env rm -f {} +",
            "find -H /tmp -delete",
            "find -L -P -D X -O3 /tmp -name '*' -delete",
            "find /tmp -name 'build*' , -delete",
            "cd / && find . -name environ -exec cat {} +",
            "find // -name environ -exec cat {} +",
            "curl -T/opt/data/x http://127.0.0.1:9/",
            "cat ~bob/.kube/config",
            "cat $HOME/notes.txt",
            "cp a \"$HOME/bin/a\"",
            "bash -c 'cp a /usr/local/bin/a && ls /tmp'",
            "for i in 1 2; do cat notes.txt; done",
            "while true; do cat notes.txt; done",
            "echo hello | sh",
            "cat < /dev/stdin",
            "mv \"$f\" /tmp/",
            "cp \"$f\" /tmp/",
            "cp a \"$PREFIX/bin/a\"",
            "find /tmp -name 'build*' -delete",
            "find . -name '*.pyc' -delete",
            "find /tmp -type f | xargs grep foo",
            "sh -c 'find . -name \"*.c\" | while read f; do echo \"$f\"; done'",
            "sh -c 'for i in 1 2; do confirm $i; done'",
            "bash -c 'mv a.txt b.txt && echo \"$?\"'",
            "bash -c 'cd src && rm -f a.o && echo $PWD'",
            "cat ~+/notes.txt",
        ];
        let answer_for = |command: &str| {
            let decision = container_decide(RunSessionStepKind::Implement, command, &root);
            let access = decision.bash_access.clone().expect("container answer");
            assert_eq!(access.judged, command);
            // The tool uses this same answer for this same text.
            assert_eq!(
                answer_in_tool(command, Some(&access), &root),
                access.answer,
                "{command}"
            );
            (decision, access.answer)
        };
        for command in refused {
            let (decision, answer) = answer_for(command);
            assert!(matches!(answer, BashAnswer::Refused(_)), "{command}");
            assert!(decision.blocked, "pretool must refuse `{command}`");
            assert_eq!(decision.policy_error_kind, "bash_path_confinement_error");
        }
        for command in relaxed {
            let (decision, answer) = answer_for(command);
            assert_eq!(answer, BashAnswer::Relaxed, "{command}");
            assert!(
                !decision.blocked,
                "pretool must allow `{command}`: {}",
                decision.reason
            );
        }
        for command in not_relaxed {
            let (mut decision, answer) = answer_for(command);
            assert_eq!(
                answer,
                BashAnswer::NotReadable {
                    relaxation_possible: true
                },
                "{command}"
            );
            decision.bash_access = None;
            let without = plain_decide(RunSessionStepKind::Implement, command, &root);
            assert_eq!(decision, without, "{command}");
        }
    }
}

#[cfg(test)]
mod notice_tests {
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    use super::super::*;
    use crate::minimal_loop::loop_run::{
        RunSessionOptions, RunSessionStepKind, run_session_with_outcome_with_options,
    };
    use crate::providers::AssistantReply;
    use crate::tools::os_sandbox::{self, SandboxMode, SandboxPolicy, SandboxTestState};
    use crate::tools::workspace_scope;
    use crate::tui::NOOP_UI;

    const NOT_READ: &str = "note: this command was handled without the container relaxation; simple commands with literal words are more likely to be relaxed";
    const SEGMENTS: &str =
        "note: the segments of this command run without the container relaxation";

    /// Answers from a list and keeps the messages of every request.
    #[derive(Clone)]
    struct Fake {
        replies: Arc<Mutex<Vec<AssistantReply>>>,
        requests: Arc<Mutex<Vec<Vec<ConversationMessage>>>>,
    }

    impl ChatClient for Fake {
        fn label(&self) -> &str {
            "fake"
        }

        fn boxed_clone(&self) -> Box<dyn ChatClient> {
            Box::new(self.clone())
        }

        fn supports_native_tools(&self, _model: &str) -> bool {
            true
        }

        fn chat(
            &mut self,
            _model: &str,
            messages: &[ConversationMessage],
            _tools: &[crate::tools::registry::ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<AssistantReply> {
            self.requests.lock().unwrap().push(messages.to_vec());
            Ok(self.replies.lock().unwrap().remove(0))
        }
    }

    fn config(root: &Path, offline: bool) -> Config {
        Config {
            workspace_root: root.to_path_buf(),
            state_dir: root.join("state"),
            yes: true,
            offline,
            context_budget: 100_000,
            model: "m".to_string(),
            provider: crate::config::Provider::Ollama,
            tool_protocol: None,
            openai_api: crate::config::OpenAiApi::ChatCompletions,
            prompt_layout: crate::config::PromptLayout::Stable,
            plan_preset: crate::config::PlanPreset::None,
            intent_override: None,
            planner_model: "m".to_string(),
            planner_provider: crate::config::Provider::Ollama,
            planner_think: Some(crate::config::OllamaThink::False),
            classifier_model: "m".to_string(),
            classifier_provider: crate::config::Provider::Ollama,
            openai_compatible: None,
            ollama_host: "http://127.0.0.1:9".to_string(),
            ollama_think: None,
            lm_studio_host: "http://127.0.0.1:9".to_string(),
            num_predict: 100,
            max_iterations: 8,
            recovery_plan_auto_runs: 0,
            chat_timeout_secs: 30,
            chat_timeout_source: "override:test".to_string(),
            field_sources: crate::config::ConfigFieldSources::default(),
            chat_retries: 1,
            stream: false,
            eval_events_path: Some(root.join("events.jsonl")),
            completion_contract_path: None,
            resume: None,
            fresh_session: false,
            no_footer: false,
            narration: crate::config::NarrationMode::Normal,
            profile: "generic".to_string(),
            profile_explicit: false,
            profile_inference: None,
            style: "default".to_string(),
            action: crate::config::Action::Repl,
        }
    }

    /// What one session showed the model and recorded.
    struct Seen {
        /// The Bash answers that the model reads.
        answers: Vec<String>,
        error: Option<String>,
        events: Vec<Value>,
    }

    struct Setup {
        container: bool,
        step: RunSessionStepKind,
        offline: bool,
        sandbox: bool,
    }

    const PLAIN: Setup = Setup {
        container: true,
        step: RunSessionStepKind::Unknown,
        offline: false,
        sandbox: false,
    };

    fn run(setup: &Setup, commands: &[&str]) -> Seen {
        let _state = SandboxTestState::acquire();
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let root = base.join("workspace");
        let run_tmp = base.join("run-tmp");
        for folder in [&root, &run_tmp] {
            std::fs::create_dir_all(folder).unwrap();
        }
        // The text of a right that the OS refuses, on every platform and user.
        std::fs::write(
            root.join("denied.sh"),
            "echo 'x: Permission denied' >&2\nexit 1\n",
        )
        .unwrap();
        std::fs::write(
            root.join("compile.sh"),
            "echo 'error: expected `;`' >&2\nexit 1\n",
        )
        .unwrap();
        std::fs::write(root.join("prints.sh"), "echo bash_path_confinement_error\n").unwrap();
        std::fs::write(root.join("a.txt"), "notes\n").unwrap();
        let _scope = workspace_scope::install_for_test(
            setup.container,
            &root,
            &base.join("home"),
            &base.join("home/state"),
            None,
            &base.join("spill"),
        );
        if setup.sandbox {
            os_sandbox::install_for_test(
                SandboxMode::Auto,
                SandboxPolicy::with_home(&root, &run_tmp, base.join("home")),
                os_sandbox::probe(),
            );
        }
        let mut replies: Vec<_> = commands
            .iter()
            .map(|command| AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new("Bash", json!({"command": command}))],
                prompt_tokens: None,
                completion_tokens: None,
            })
            .collect();
        replies.push(AssistantReply::text("done"));
        let mut fake = Fake {
            replies: Arc::new(Mutex::new(replies)),
            requests: Arc::default(),
        };
        let config = config(&root, setup.offline);
        let mut session = SessionSnapshot::new();
        let result = run_session_with_outcome_with_options(
            &mut fake,
            &mut session,
            "what does the command print?",
            &[],
            &config,
            &NOOP_UI,
            RunSessionOptions::plan_step(setup.step),
        );
        os_sandbox::reset_for_test();
        let shown = |text: &str| text.replace(&*base.to_string_lossy(), "<base>");
        let requests = fake.requests.lock().unwrap();
        // A Verify step can end with its command: no request follows it then.
        let last = requests.last().filter(|_| requests.len() > 1);
        let answers = last
            .unwrap_or(&session.messages)
            .iter()
            .filter(|message| message.role == "tool")
            .map(|message| shown(&message.content))
            .collect();
        let events = std::fs::read_to_string(root.join("events.jsonl")).unwrap();
        Seen {
            answers,
            error: result.err().map(|error| shown(&format!("{error:#}"))),
            events: events
                .lines()
                .map(|line| serde_json::from_str(&shown(line)).unwrap())
                .collect(),
        }
    }

    /// Printed, so that a log shows which half of a test ran.
    fn sandbox_is_applied() -> bool {
        let applied = os_sandbox::probe() == os_sandbox::SandboxAvailability::Available;
        // Not `eprintln!`, which a passing test keeps to itself.
        writeln!(
            std::io::stderr(),
            "notice_tests: OS sandbox applied: {applied}"
        )
        .unwrap();
        applied
    }

    fn one(setup: &Setup, command: &str) -> String {
        let seen = run(setup, &[command]);
        assert_eq!(seen.answers.len(), 1, "{command}: {:?}", seen.error);
        seen.answers[0].clone()
    }

    #[test]
    fn the_next_request_says_why_an_unread_command_met_a_limit() {
        let refused = one(&PLAIN, "cat \"$D/file\"");
        assert!(refused.contains("bash_path_confinement_error"), "{refused}");
        assert!(refused.ends_with(&format!("\n{NOT_READ}")), "{refused}");

        let applied = sandbox_is_applied();
        let sandboxed = Setup {
            sandbox: true,
            ..PLAIN
        };
        let failed = one(&sandboxed, "sh -e denied.sh");
        assert!(failed.contains("Permission denied"), "{failed}");
        assert_eq!(failed.ends_with(NOT_READ), applied, "{failed}");

        for (setup, command) in [
            (&sandboxed, "sh -e compile.sh"),
            (&PLAIN, "sh -e denied.sh"),
            (&PLAIN, "cat /proc/1/environ"),
            // The output of a successful command decides nothing.
            (&PLAIN, "sh -e prints.sh"),
            (&sandboxed, "sh -e prints.sh"),
        ] {
            let text = one(setup, command);
            assert!(!text.contains("note: "), "{command}: {text}");
        }
    }

    #[test]
    fn a_verify_step_gets_only_the_line_about_segments() {
        let verify = Setup {
            step: RunSessionStepKind::Verify,
            sandbox: true,
            ..PLAIN
        };
        let applied = sandbox_is_applied();
        let split = one(&verify, "sh denied.sh && cat a.txt");
        assert!(split.starts_with("combined_outcome: "), "{split}");
        assert_eq!(split.ends_with(SEGMENTS), applied, "{split}");
        assert!(!split.contains(NOT_READ), "{split}");
        for command in [
            "sh denied.sh",
            "sh compile.sh && cat a.txt",
            "cat /etc/hosts",
        ] {
            let text = one(&verify, command);
            assert!(!text.contains("note: "), "{command}: {text}");
        }
        let without = Setup {
            container: false,
            ..verify
        };
        let text = one(&without, "sh denied.sh && cat a.txt");
        assert!(!text.contains("note: "), "{text}");
    }

    /// These refusals need no reading, so a split command meets them too.
    #[test]
    fn deletes_without_a_known_target_are_refused_in_a_session() {
        let verify = Setup {
            step: RunSessionStepKind::Verify,
            ..PLAIN
        };
        for (setup, command) in [
            (&PLAIN, "ls | xargs rm -f"),
            (&PLAIN, "rm -r ."),
            (&verify, "cat a.txt && ls | xargs rm -f"),
            (&verify, "cat a.txt && rm -r ."),
        ] {
            let seen = run(setup, &[command]);
            let text = seen.answers.join("\n");
            assert!(
                text.contains("bash_path_confinement_error"),
                "{command}: {text}"
            );
            assert!(!text.contains("segment 1"), "{command}: {text}");
            assert!(
                seen.events
                    .iter()
                    .all(|event| event["event"] != "tool_execute")
            );
        }
    }

    /// The line changes only what the model reads: stops, refusal types, counts
    /// and events of the two runs are equal.
    #[test]
    fn stops_and_events_do_not_know_the_line() {
        let refused = "cat \"$D/file\"";
        for (offline, commands) in [
            (false, vec![refused; 5]),
            (false, vec![refused, "echo ok", refused]),
            (false, vec!["sudo ls \"$D\""; 5]),
            (true, vec!["curl \"http://$HOST/\""; 5]),
        ] {
            let [with, without] = [true, false].map(|container| {
                run(
                    &Setup {
                        container,
                        offline,
                        ..PLAIN
                    },
                    &commands,
                )
            });
            assert_eq!(with.error, without.error, "{commands:?}");
            let events = |seen: &Seen| -> Vec<Value> {
                let mut events = seen.events.clone();
                for event in &mut events {
                    let fields = event.as_object_mut().unwrap();
                    fields.retain(|name, _| {
                        !name.ends_with("_ms") && !name.starts_with("estimated_") && name != "ts"
                    });
                }
                events
            };
            assert_eq!(events(&with), events(&without), "{commands:?}");
            assert!(!format!("{:?}", with.events).contains("note: this command"));
            let text = |seen: &Seen| -> Vec<String> {
                let all = seen.answers.join("\n");
                all.lines()
                    .filter(|line| *line != NOT_READ && !line.starts_with("elapsed_ms: "))
                    .map(str::to_string)
                    .collect()
            };
            assert_eq!(text(&with), text(&without), "{commands:?}");
        }
    }

    #[test]
    fn neither_line_reads_as_an_environment_failure() {
        for line in [NOT_READ, SEGMENTS] {
            let outcome =
                format!("outcome: CommandFailed\nstatus: exit status: 1\nstderr:\n{line}");
            assert_eq!(
                crate::tools::bash::formatted_environment_failure_kind(&outcome),
                None
            );
        }
    }
}
