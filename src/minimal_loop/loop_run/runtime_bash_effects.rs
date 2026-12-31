use std::time::Instant;

use super::*;
use crate::config::bash_timeout::CallLimit;

/// The parts of one split Bash call and the limit that they share.
struct SplitBashCall<'a> {
    segments: &'a [RuntimeNormalizedCommandSegment],
    root: &'a Path,
    profile: &'a str,
    setup_authority: NodeDependencySetupAuthority,
    offline: bool,
    eval_events_path: Option<&'a Path>,
    limit: CallLimit,
}

#[allow(clippy::too_many_arguments, reason = "cancel closures plus ctx")]
pub(super) fn execute_split_runtime_bash<F, G>(
    segments: &[RuntimeNormalizedCommandSegment],
    root: &Path,
    profile: &str,
    setup_authority: NodeDependencySetupAuthority,
    offline: bool,
    eval_events_path: Option<&Path>,
    is_cancelled: F,
    is_force_cancelled: G,
) -> anyhow::Result<String>
where
    F: Fn() -> bool,
    G: Fn() -> bool,
{
    let call = SplitBashCall {
        segments,
        root,
        profile,
        setup_authority,
        offline,
        eval_events_path,
        limit: CallLimit::default(),
    };
    execute_split_call(call, is_cancelled, is_force_cancelled)
}

fn execute_split_call<F, G>(
    call: SplitBashCall<'_>,
    is_cancelled: F,
    is_force_cancelled: G,
) -> anyhow::Result<String>
where
    F: Fn() -> bool,
    G: Fn() -> bool,
{
    let SplitBashCall {
        segments,
        root,
        profile,
        setup_authority,
        offline,
        eval_events_path,
        limit,
    } = call;
    // Every part runs against this one start: one call has one deadline.
    let started = Instant::now();
    let mut out = Vec::new();
    let mut and_chain_failed = false;
    let mut first_failure: Option<(usize, String, BashOutcomeKind)> = None;
    for (index, segment) in segments.iter().enumerate() {
        if segment.connector == RuntimeCommandConnector::Always {
            and_chain_failed = false;
        }
        if segment.connector == RuntimeCommandConnector::AndThen && and_chain_failed {
            out.push(format!(
                "segment {} skipped by && short-circuit: {}",
                index + 1,
                segment.command.as_str()
            ));
            continue;
        }
        let command = segment.command.as_str();
        match &segment.command {
            RuntimeNormalizedCommand::DependencyInstall { family, .. } => {
                let setup = run_runtime_verify_install_substitution(
                    root,
                    profile,
                    command,
                    *family,
                    setup_authority,
                    offline,
                    eval_events_path,
                );
                let passed = runtime_dependency_setup_allows_verify_continuation(&setup);
                out.push(format!(
                    "segment {} install substituted: {}\nsetup_status: {}\nfeedback: dependency installs are owned by the runtime; verify with the build/test command alone.",
                    index + 1,
                    command,
                    setup.status.as_str()
                ));
                and_chain_failed = !passed;
                if !passed {
                    first_failure.get_or_insert(failed_segment(index + 1, command));
                }
            }
            RuntimeNormalizedCommand::HostCheck(check) => {
                let (text, passed) = check.execute(root, profile, index + 1);
                out.push(text);
                and_chain_failed = !passed;
                if !passed {
                    first_failure.get_or_insert(failed_segment(index + 1, command));
                }
            }
            RuntimeNormalizedCommand::Verify(verify_command) => {
                let command = verify_command.as_str();
                let outcome = crate::tools::bash::run_structured_part(
                    command,
                    root,
                    offline,
                    limit,
                    started,
                    &is_cancelled,
                    &is_force_cancelled,
                )?;
                match outcome.kind {
                    BashOutcomeKind::Blocked => bail!("{}", outcome.summary),
                    BashOutcomeKind::Timeout => bail!(
                        "command_timeout: {command}\n{}",
                        crate::tools::bash::format_outcome(&outcome)
                    ),
                    BashOutcomeKind::Cancelled => bail!(
                        "command_aborted_by_user: interrupted by user: {command}\n{}",
                        crate::tools::bash::format_outcome(&outcome)
                    ),
                    BashOutcomeKind::Success | BashOutcomeKind::CommandFailed => {}
                }
                out.push(format!(
                    "segment {} command: {}\n{}",
                    index + 1,
                    command,
                    crate::tools::bash::format_outcome(&outcome)
                ));
                if outcome.kind == BashOutcomeKind::Success {
                    and_chain_failed = false;
                } else {
                    and_chain_failed = true;
                    first_failure.get_or_insert((index + 1, command.to_string(), outcome.kind));
                }
            }
        }
    }
    let combined = if let Some((index, command, kind)) = first_failure {
        format!("combined_outcome: {kind:?}\nfailing_segment: {index} `{command}`")
    } else {
        "combined_outcome: Success".to_string()
    };
    Ok(format!("{combined}\n{}", out.join("\n\n")))
}

fn failed_segment(number: usize, command: &str) -> (usize, String, BashOutcomeKind) {
    (number, command.to_string(), BashOutcomeKind::CommandFailed)
}

fn run_runtime_verify_install_substitution(
    root: &Path,
    profile: &str,
    command: &str,
    family: VerifyInstallCommandFamily,
    setup_authority: NodeDependencySetupAuthority,
    offline: bool,
    eval_events_path: Option<&Path>,
) -> dependency_setup::NodeDependencySetupObservation {
    let requirement = match family {
        VerifyInstallCommandFamily::Python => {
            dependency_setup::requirement_for_python_cli_dependencies(
                root,
                Some("python-cli"),
                "verify_segment dependency reconciliation",
                setup_authority,
            )
        }
        VerifyInstallCommandFamily::Node => {
            let canonical = profile.trim().to_ascii_lowercase();
            if canonical == "nextjs"
                && dependency_setup::package_json_declares_dependencies(root)
                && !dependency_setup::next_build_dependencies_ready(root)
            {
                dependency_setup::requirement_for_next_build(
                    root,
                    Some("nextjs"),
                    "verify_segment dependency reconciliation",
                    setup_authority,
                )
            } else {
                dependency_setup::requirement_for_node_declared_dependencies(
                    root,
                    Some(profile),
                    "verify_segment dependency reconciliation",
                    setup_authority,
                )
            }
        }
    };
    let setup = dependency_setup::run_node_dependency_setup_with_program_and_offline(
        root,
        &requirement,
        Path::new("npm"),
        offline,
    );
    eval_events::emit(
        eval_events_path,
        json!({
            "event": "verify_install_substituted",
            "trigger": "verify_segment",
            "command": eval_events::body_snippet(command),
            "family": family.as_str(),
            "setup_kind": setup.setup_kind.as_str(),
            "setup_status": setup.status.as_str(),
            "setup_attempted": setup.attempted,
            "setup_authority": setup.authority.as_str(),
            "feedback": "dependency installs are owned by the runtime; verify with the build/test command alone.",
        }),
    );
    setup
}

fn runtime_dependency_setup_allows_verify_continuation(
    setup: &dependency_setup::NodeDependencySetupObservation,
) -> bool {
    matches!(
        setup.status,
        NodeDependencySetupStatus::Passed | NodeDependencySetupStatus::NotRequired
    ) || setup.primary_reason.contains("already present")
        || setup.primary_reason.contains("has no dependency table")
        || setup
            .primary_reason
            .contains("has no project.dependencies table")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::planner::verify::normalize_runtime_bash_command_for_boundary;

    fn run_split(root: &Path, command: &str, limit: CallLimit) -> anyhow::Result<String> {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let plan = normalize_runtime_bash_command_for_boundary(command, root).unwrap();
        assert!(plan.segments.len() > 1, "{plan:?}");
        let call = SplitBashCall {
            segments: &plan.segments,
            root,
            profile: "generic",
            setup_authority: NodeDependencySetupAuthority::None,
            offline: true,
            eval_events_path: None,
            limit,
        };
        execute_split_call(call, || false, || false)
    }

    #[test]
    fn all_parts_of_one_call_share_one_deadline() {
        let limit = CallLimit::configured(Duration::from_millis(1500));
        let root = tempfile::tempdir().unwrap();
        let error = run_split(root.path(), "sleep 1 && sleep 1", limit)
            .expect_err("the second part passes the shared deadline");
        let message = error.to_string();
        assert!(
            message.contains("command timed out after 1500 ms (configured limit)"),
            "{message}"
        );
    }

    #[test]
    fn no_part_starts_after_the_deadline() {
        let limit = CallLimit::within_step(Duration::from_secs(60), Duration::ZERO);
        // Starting a process in a directory that is not there fails, so a
        // timeout here means that none was started.
        let root = tempfile::tempdir().unwrap();
        let error = run_split(&root.path().join("gone"), "true && true", limit)
            .expect_err("no time is left");
        let message = error.to_string();
        assert!(message.starts_with("command_timeout: true\n"), "{message}");
        assert!(message.contains("(time left for the step)"), "{message}");
    }
}
