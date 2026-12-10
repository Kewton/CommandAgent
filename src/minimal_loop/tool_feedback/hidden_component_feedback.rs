//! Issue #1325: a path under a hidden component (`target`, `node_modules`,
//! `coverage`, `.next`, `__pycache__`, `.cache`, `.git`) is refused with a
//! typed error. The generic recoverable feedback would tell the model to retry
//! the same call with a valid JSON object, which is misleading: the arguments
//! were valid and the path is the problem. This leaf names the component and
//! says the path is treated as generated output, before the missing-`Read` and
//! schema feedback.

pub(super) fn refusal(name: &str, error: &anyhow::Error) -> Option<String> {
    let refusal = crate::tools::workspace_policy::hidden_component_from_error(error)?;
    Some(format!(
        "Tool call `{name}` was rejected: {error}. The path is treated as generated output, so this call read or wrote nothing. Retry with a different workspace-relative path; a source path under the `{}` name is visible only when Git tracks it at the start of the run.",
        refusal.component
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hidden_component_error(component: &str) -> anyhow::Error {
        anyhow::Error::new(crate::tools::workspace_policy::HiddenComponentAccess {
            component: component.to_string(),
        })
    }

    #[test]
    fn feedback_names_the_component_and_generated_output() {
        let error = hidden_component_error("target");
        let feedback = refusal("Read", &error).unwrap();

        assert!(feedback.contains("`target`"), "{feedback}");
        assert!(feedback.contains("generated output"), "{feedback}");
        assert!(!feedback.contains("valid JSON object"), "{feedback}");
    }

    #[test]
    fn other_refusals_keep_the_default_feedback() {
        let error = anyhow::anyhow!(
            "workspace_policy_blocked: path component `target` is hidden from normal tasks"
        );

        assert!(refusal("Read", &error).is_none());
    }
}
