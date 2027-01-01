//! Command-local evidence. Classification never substitutes for executing a verifier.

use super::{VerifyCommandKind, WorkspaceEvidence, has_test_artifact};

#[path = "verify_command_classification/import_check.rs"]
pub(crate) mod import_check;
#[path = "verify_command_classification/node_checks.rs"]
mod node_checks;
#[path = "verify_command_classification/package_script_check.rs"]
pub(crate) mod package_script_check;
#[path = "verify_command_classification/structural_checks.rs"]
mod structural_checks;

/// The repair line for a Node verify command refused for `detail`.
pub(super) fn node_repair_guidance(command: &str, detail: &str) -> String {
    node_checks::repair_guidance(command, detail)
}

pub(super) fn node_command_kind(
    command: &str,
    workspace: &WorkspaceEvidence,
) -> Option<VerifyCommandKind> {
    node_verdict(command, workspace).map(|(kind, _)| kind)
}

/// Why `node_smoke_without_assertion` was reported for this command, if it was.
pub(super) fn node_weak_detail(command: &str, workspace: &WorkspaceEvidence) -> Option<String> {
    node_verdict(command, workspace)?.1
}

fn node_verdict(
    command: &str,
    workspace: &WorkspaceEvidence,
) -> Option<(VerifyCommandKind, Option<String>)> {
    // The host's package script judgement is what the inline `node -p` predicate
    // was (Issue #879): the same static syntax evidence, and no stronger. Only an
    // exact declared token counts; an altered one is not evidence at all.
    if crate::planner::profiles::nextjs::package_script_check::parse(command).is_some() {
        return Some((VerifyCommandKind::StaticSyntax, None));
    }
    // The hook, includes and source tokens stand for the inline text they replaced
    // (Issue #881) and are classified exactly as that text was.
    if let Some(inline) = crate::planner::profiles::nextjs::source_checks::legacy_for_token(command)
    {
        return node_verdict(&inline, workspace);
    }
    let program = command.split_whitespace().next()?;
    if !matches!(program, "node" | "npm" | "pnpm" | "yarn") {
        return None;
    }
    let weak = |detail: &str| {
        Some((
            VerifyCommandKind::Weak("node_smoke_without_assertion".into()),
            Some(detail.to_string()),
        ))
    };
    let Some(words) = single_command_words(command) else {
        return weak("command_not_single_literal");
    };
    let args = &words[1..];
    let test_runner = if program == "node" {
        args.first().is_some_and(|arg| arg == "--test")
    } else {
        args.first().is_some_and(|arg| arg == "test")
            || args.first().is_some_and(|arg| arg == "run")
                && args.get(1).is_some_and(|arg| arg == "test")
    };
    if test_runner {
        let kind = if has_test_artifact(workspace) {
            VerifyCommandKind::Test
        } else {
            VerifyCommandKind::Weak("node_test_without_test_artifact".into())
        };
        return Some((kind, None));
    }
    if program != "node" {
        return None;
    }
    // These exact generated predicates still execute in the completion contract.
    // Treating them as syntax checks does not let them supply business evidence.
    if crate::planner::profiles::nextjs::recovery_authority::is_generated_hook_check(command) {
        return Some((VerifyCommandKind::StaticSyntax, None));
    }
    if structural_checks::recognizes(command)
        || import_check::export_set_target(command).is_some()
        || import_check::require_export_set_target(command).is_some()
        || package_script_check::comparison(command).is_some()
        || package_script_check::predicate(command).is_some()
    {
        return Some((VerifyCommandKind::StaticSyntax, None));
    }
    if import_check::strengthened_target(command).is_some() {
        return Some((VerifyCommandKind::Test, None));
    }
    let Some(first) = args.first() else {
        return weak("no_script_argument");
    };
    let rejection = if let Some(inline) = inline_argument(args) {
        if inline.executable {
            node_checks::assertion_rejection(inline.source)
        } else {
            Some("inline_not_executable".to_string())
        }
    } else {
        match first.as_str() {
            option if option.starts_with('-') => Some("node_option_before_script".to_string()),
            path => {
                let path = std::path::Path::new(path);
                let mut normalized = std::path::PathBuf::new();
                for component in path.components() {
                    match component {
                        std::path::Component::CurDir => {}
                        std::path::Component::Normal(part) => normalized.push(part),
                        _ => return weak("script_path_not_plain_relative"),
                    }
                }
                match workspace
                    .source_files
                    .iter()
                    .chain(&workspace.test_files)
                    .chain(&workspace.unchanged_files)
                    .find(|file| std::path::Path::new(&file.rel) == normalized)
                {
                    Some(file) => node_checks::assertion_rejection(&file.content),
                    None => Some("script_not_in_workspace_evidence".to_string()),
                }
            }
        }
    };
    match rejection {
        None => Some((VerifyCommandKind::Test, None)),
        Some(detail) => weak(&detail),
    }
}

pub(crate) struct InlineArgument<'a> {
    pub(crate) source: &'a str,
    pub(crate) executable: bool,
}

/// Separate inline flags and --eval= execute a supplied source. Node 24 rejects
/// glued short flags; --print= does not execute its value. Those immutable forms
/// still need diagnosis, but must never gain assertion evidence.
pub(crate) fn inline_argument(args: &[String]) -> Option<InlineArgument<'_>> {
    let first = args.first()?.as_str();
    if matches!(first, "-e" | "--eval" | "-p" | "--print") {
        return args.get(1).map(|source| InlineArgument {
            source,
            executable: true,
        });
    }
    ["--eval=", "--print=", "-e", "-p"]
        .iter()
        .find_map(|prefix| {
            first.strip_prefix(prefix).map(|source| InlineArgument {
                source,
                executable: *prefix == "--eval=",
            })
        })
}

/// Deliberately accept only literal words in a single foreground command. Shell
/// control/expansion must never turn a failing check into successful evidence.
pub(crate) fn single_command_words(command: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut started = false;
    let mut chars = command.chars();
    while let Some(ch) = chars.next() {
        if quote == Some('\'') {
            if ch == '\'' {
                quote = None;
            } else {
                word.push(ch);
            }
        } else if ch == '$' || ch == '`' {
            return None;
        } else if ch == '\\' {
            let escaped = chars.next()?;
            if quote == Some('"') && !matches!(escaped, '"' | '\\') {
                word.push('\\');
            }
            word.push(escaped);
            started = true;
        } else if quote == Some('"') {
            if ch == '"' {
                quote = None;
            } else {
                word.push(ch);
            }
        } else if matches!(ch, '\'' | '"') {
            quote = Some(ch);
            started = true;
        } else if matches!(ch, ';' | '|' | '&' | '>' | '<' | '\n' | '\r' | '(' | ')') {
            return None;
        } else if ch.is_whitespace() {
            if started {
                words.push(std::mem::take(&mut word));
                started = false;
            }
        } else {
            word.push(ch);
            started = true;
        }
    }
    if quote.is_some() {
        return None;
    }
    if started {
        words.push(word);
    }
    (!words.is_empty()).then_some(words)
}

#[cfg(test)]
#[path = "verify_command_classification/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "verify_command_classification/issue474_tests.rs"]
mod issue474_tests;

#[cfg(test)]
#[path = "verify_command_classification/issue479_tests.rs"]
mod issue479_tests;

#[cfg(test)]
#[path = "verify_command_classification/issue494_tests.rs"]
mod issue494_tests;
