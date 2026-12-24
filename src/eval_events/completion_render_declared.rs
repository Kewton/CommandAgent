//! Declared verification lines for the human completion summary
//! (Issue #1515). Nothing is added when no declaration is active.

use super::CompletionProjection;

pub(super) fn push_declared_verify(lines: &mut Vec<String>, projection: &CompletionProjection) {
    if !projection.profile_inference_suppressed.is_empty() {
        lines.push(format!(
            "profile_inference_suppressed: {} (that profile's checks are not run)",
            projection.profile_inference_suppressed
        ));
    }
    for command in &projection.declared_verify_commands {
        lines.push(format!("user-declared command: {command}"));
    }
    if !projection.declared_verify_commands.is_empty() {
        lines.push(
            "Declared verification is trusted as approved; passing shows only that the command passed on the final tree and does not vouch for how strong it is."
                .to_string(),
        );
    }
    if !projection.declared_verify_results.is_empty() {
        lines.push("Declared verify command results:".to_string());
        for result in &projection.declared_verify_results {
            let exit = result
                .exit_code
                .map(|code| format!(", exit={code}"))
                .unwrap_or_default();
            let note = if result.note.is_empty() {
                String::new()
            } else {
                format!("; {}", result.note)
            };
            lines.push(format!(
                "- `{}`: {}{exit} ({}){note}",
                result.command, result.status, result.source
            ));
        }
    }
    if !projection.declared_verify_verified_mark.is_empty() {
        lines.push(format!(
            "Verified trustworthy mark: {}",
            projection.declared_verify_verified_mark
        ));
    }
    if !projection.declared_verify_note.is_empty() {
        lines.push(format!(
            "Declared verification: {}",
            projection.declared_verify_note
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eval_events::{CompletionSnapshot, DeclaredVerifyResult, project_completion};

    #[test]
    fn no_lines_without_a_declaration_or_suppressed_inference() {
        let projection = project_completion(true, &CompletionSnapshot::empty());
        let mut lines = Vec::new();
        lines.push("status".to_string());
        push_declared_verify(&mut lines, &projection);
        assert_eq!(lines, vec!["status".to_string()]);
    }

    #[test]
    fn declaration_lines_name_the_command_results_and_trust_boundary() {
        let mut projection = project_completion(true, &CompletionSnapshot::empty());
        projection.profile_inference_suppressed = "nextjs".to_string();
        projection.declared_verify_commands = vec!["python3 -m pytest -q".to_string()];
        projection.declared_verify_results = vec![DeclaredVerifyResult {
            command: "python3 -m pytest -q".to_string(),
            exit_code: Some(0),
            status: "passed".to_string(),
            source: "declared".to_string(),
            note: String::new(),
        }];
        projection.declared_verify_note = "declared_verify_note".to_string();
        let mut lines = Vec::new();
        push_declared_verify(&mut lines, &projection);
        let joined = lines.join("\n");
        assert!(
            joined.contains(
                "profile_inference_suppressed: nextjs (that profile's checks are not run)"
            )
        );
        assert!(joined.contains("user-declared command: python3 -m pytest -q"));
        assert!(joined.contains("trusted as approved"));
        assert!(joined.contains("- `python3 -m pytest -q`: passed, exit=0 (declared)"));
        assert!(joined.contains("Declared verification: declared_verify_note"));
    }
}
