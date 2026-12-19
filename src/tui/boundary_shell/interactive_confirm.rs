use std::path::PathBuf;

use super::{BoundaryShell, BoundaryState};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmInput {
    Confirm,
    Cancel,
    EmptyRefused,
    ShorthandRefused(String),
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateOneInput {
    Confirm { supplied_hash: String },
    Cancel,
    EmptyRefused { message: &'static str },
    ShorthandRefused { message: String },
    Other,
}

pub fn awaiting_confirmation_hash(state: &BoundaryState) -> Option<&str> {
    match state {
        BoundaryState::AwaitingConfirmation { card_hash, .. } => Some(card_hash.as_str()),
        _ => None,
    }
}

pub fn classify(
    raw_line: &str,
    awaiting: bool,
    strict: bool,
    is_tty: bool,
    from_queue: bool,
) -> ConfirmInput {
    if !awaiting {
        return ConfirmInput::Other;
    }
    if raw_line.chars().all(char::is_whitespace) {
        return ConfirmInput::EmptyRefused;
    }
    let single_line = raw_line
        .strip_suffix("\r\n")
        .or_else(|| raw_line.strip_suffix('\n'))
        .or_else(|| raw_line.strip_suffix('\r'))
        .unwrap_or(raw_line);
    if single_line.contains('\n') || single_line.contains('\r') {
        return ConfirmInput::Other;
    }
    let trimmed = single_line.trim_matches(|ch| ch == ' ' || ch == '\t');
    if trimmed.is_empty() {
        return ConfirmInput::EmptyRefused;
    }
    let lowered = trimmed.to_ascii_lowercase();
    if is_shorthand_confirm(&lowered) {
        if from_queue {
            return ConfirmInput::ShorthandRefused(
                "queued input cannot confirm the pending Gate 1 card; enter `y`, `yes`, or `/confirm` at the prompt after reviewing the card".to_string(),
            );
        }
        if strict {
            return ConfirmInput::ShorthandRefused(
                "COMMANDAGENT_STRICT_CONFIRM=1 requires the full Gate 1 confirmation hash; `y`, `yes`, and bare `/confirm` are refused".to_string(),
            );
        }
        if !is_tty {
            return ConfirmInput::ShorthandRefused(
                "non-TTY confirmation requires an explicit Gate 1 hash; `y`, `yes`, and bare `/confirm` are refused".to_string(),
            );
        }
        return ConfirmInput::Confirm;
    }
    if is_shorthand_cancel(&lowered) {
        return ConfirmInput::Cancel;
    }
    ConfirmInput::Other
}

pub fn handle_gate_one_input(
    raw_line: &str,
    normalized_line: &str,
    awaiting_hash: Option<&str>,
    strict: bool,
    is_tty: bool,
    from_queue: bool,
) -> GateOneInput {
    handle_gate_one_input_with_explicit(
        raw_line,
        normalized_line.strip_prefix("/confirm ").map(str::trim),
        awaiting_hash,
        strict,
        is_tty,
        from_queue,
    )
}

pub fn handle_gate_one_input_with_explicit(
    raw_line: &str,
    explicit_confirm: Option<&str>,
    awaiting_hash: Option<&str>,
    strict: bool,
    is_tty: bool,
    from_queue: bool,
) -> GateOneInput {
    match classify(
        raw_line,
        awaiting_hash.is_some(),
        strict,
        is_tty,
        from_queue,
    ) {
        ConfirmInput::Confirm => match awaiting_hash {
            Some(hash) => GateOneInput::Confirm {
                supplied_hash: hash.to_string(),
            },
            None => GateOneInput::Other,
        },
        ConfirmInput::Cancel => GateOneInput::Cancel,
        ConfirmInput::EmptyRefused => GateOneInput::EmptyRefused {
            message: empty_enter_message(strict, is_tty),
        },
        ConfirmInput::ShorthandRefused(message) => GateOneInput::ShorthandRefused { message },
        ConfirmInput::Other => match explicit_confirm {
            Some(supplied) => GateOneInput::Confirm {
                supplied_hash: supplied.to_string(),
            },
            None => GateOneInput::Other,
        },
    }
}

pub fn cancel_pending_gate_one(
    shell: &mut BoundaryShell,
    active_pack_directory: &mut Option<PathBuf>,
) -> anyhow::Result<()> {
    shell.cancel_pending_confirmation()?;
    *active_pack_directory = None;
    Ok(())
}

fn empty_enter_message(strict: bool, is_tty: bool) -> &'static str {
    if strict {
        "Empty Enter does not confirm the pending Gate 1 card. COMMANDAGENT_STRICT_CONFIRM=1 requires the full Gate 1 confirmation hash: enter `/confirm sha256:<full hash>`, or `n`, `no`, or `/cancel` to discard it."
    } else if !is_tty {
        "Empty Enter does not confirm the pending Gate 1 card. Non-TTY confirmation requires an explicit Gate 1 hash: enter `/confirm sha256:<hash>`, or `n`, `no`, or `/cancel` to discard it."
    } else {
        "Empty Enter does not confirm the pending Gate 1 card. Enter `y`, `yes`, or `/confirm` to approve, or `n`, `no`, or `/cancel` to discard it."
    }
}

fn is_shorthand_confirm(lowered: &str) -> bool {
    matches!(lowered, "y" | "yes" | "/confirm")
}

fn is_shorthand_cancel(lowered: &str) -> bool {
    matches!(lowered, "n" | "no" | "/cancel")
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: &str = "sha256:77cd5e23a8f4b0c1d2e3f405162738495a6b7c8d9e0f1a2b3c4d5e6f708192a3";

    #[test]
    fn non_awaiting_input_is_never_shorthand() {
        for line in ["y", "yes", "/confirm", "n", "no", "/cancel", "", "  "] {
            assert_eq!(
                classify(line, false, false, true, false),
                ConfirmInput::Other,
                "{line:?}"
            );
            assert_eq!(
                classify(line, false, true, false, true),
                ConfirmInput::Other,
                "{line:?}"
            );
        }
    }

    #[test]
    fn interactive_tty_confirms_only_exact_trimmed_shorthands() {
        for line in [
            "y",
            "Y",
            "  yes ",
            "YES",
            "/confirm",
            "  /CONFIRM\t",
            "y\n",
            "y\r\n",
            "y\r",
        ] {
            assert_eq!(
                classify(line, true, false, true, false),
                ConfirmInput::Confirm,
                "{line:?}"
            );
        }
        for line in [
            "yes, also add tests",
            "yes please",
            "y not",
            "no thanks",
            "cancel",
            "/confirm sha256:77cd5e23",
        ] {
            assert_eq!(
                classify(line, true, false, true, false),
                ConfirmInput::Other,
                "{line:?}"
            );
        }
    }

    #[test]
    fn interactive_tty_rejects_multiline_pastes_and_continuations() {
        for line in ["\ny\n", "y\n\n", "y\r\n\r\n", "y\\\n", "\\\ny", "y\nmore"] {
            assert_eq!(
                classify(line, true, false, true, false),
                ConfirmInput::Other,
                "{line:?}"
            );
        }
    }

    #[test]
    fn interactive_tty_discards_only_exact_trimmed_cancel_shorthands() {
        for line in ["n", "N", " no ", "/cancel", " /CANCEL "] {
            assert_eq!(
                classify(line, true, false, true, false),
                ConfirmInput::Cancel,
                "{line:?}"
            );
        }
        for line in ["no thanks", "nope", "/cancel now"] {
            assert_eq!(
                classify(line, true, false, true, false),
                ConfirmInput::Other,
                "{line:?}"
            );
        }
    }

    #[test]
    fn awaiting_input_refuses_empty_enter() {
        for line in ["", "   ", "\t \r\n", "\n", "\r\n"] {
            assert_eq!(
                classify(line, true, false, true, false),
                ConfirmInput::EmptyRefused,
                "{line:?}"
            );
            assert_eq!(
                classify(line, true, true, false, false),
                ConfirmInput::EmptyRefused,
                "{line:?}"
            );
        }
    }

    #[test]
    fn strict_and_non_tty_refuse_confirm_shorthand_with_hash_guidance() {
        for line in ["y", "yes", "/confirm", " Y ", "/CONFIRM"] {
            match classify(line, true, true, true, false) {
                ConfirmInput::ShorthandRefused(reason) => {
                    assert!(
                        reason.contains("full Gate 1 confirmation hash"),
                        "{line:?}: {reason}"
                    );
                }
                other => panic!("{line:?}: {other:?}"),
            }
            match classify(line, true, false, false, false) {
                ConfirmInput::ShorthandRefused(reason) => {
                    assert!(
                        reason.contains("explicit Gate 1 hash"),
                        "{line:?}: {reason}"
                    );
                }
                other => panic!("{line:?}: {other:?}"),
            }
        }
        for line in ["n", "no", "/cancel"] {
            assert_eq!(
                classify(line, true, true, true, false),
                ConfirmInput::Cancel,
                "{line:?}"
            );
            assert_eq!(
                classify(line, true, false, false, false),
                ConfirmInput::Cancel,
                "{line:?}"
            );
        }
    }

    #[test]
    fn gate_one_input_refuses_queued_confirm_shorthand() {
        for line in ["y", "yes", "/confirm", "  Y  "] {
            match handle_gate_one_input(line, line.trim(), Some(HASH), false, true, true) {
                GateOneInput::ShorthandRefused { message } => {
                    assert!(message.contains("queued input"), "{line:?}: {message}");
                }
                other => panic!("{line:?}: {other:?}"),
            }
        }
        assert_eq!(
            handle_gate_one_input(
                "/confirm sha256:77cd5e23",
                "/confirm sha256:77cd5e23",
                Some(HASH),
                false,
                true,
                true,
            ),
            GateOneInput::Confirm {
                supplied_hash: "sha256:77cd5e23".to_string()
            }
        );
    }

    #[test]
    fn gate_one_input_resolves_tty_shorthand_to_the_pending_card_hash() {
        for line in ["y", "yes", "/confirm", " y\n", "  YES\t"] {
            assert_eq!(
                handle_gate_one_input(line, line.trim(), Some(HASH), false, true, false),
                GateOneInput::Confirm {
                    supplied_hash: HASH.to_string()
                },
                "{line:?}"
            );
        }
        assert_eq!(
            handle_gate_one_input(
                "/confirm sha256:77cd5e23",
                "/confirm sha256:77cd5e23",
                Some(HASH),
                false,
                true,
                false,
            ),
            GateOneInput::Confirm {
                supplied_hash: "sha256:77cd5e23".to_string()
            }
        );
        for line in ["\ny\n", "y\n\n", "y\r\n\r\n", "y\\\n", "\\\ny", "y\nmore"] {
            assert_eq!(
                handle_gate_one_input(line, line.trim(), Some(HASH), false, true, false),
                GateOneInput::Other,
                "{line:?}"
            );
        }
    }

    #[test]
    fn gate_one_input_strict_and_non_tty_stdout_refuse_and_tailor_empty_guidance() {
        for line in ["y", "yes", "/confirm"] {
            match handle_gate_one_input(line, line, Some(HASH), true, true, false) {
                GateOneInput::ShorthandRefused { message } => {
                    assert!(
                        message.contains("full Gate 1 confirmation hash"),
                        "{message}"
                    );
                }
                other => panic!("{line:?}: {other:?}"),
            }
            match handle_gate_one_input(line, line, Some(HASH), false, false, false) {
                GateOneInput::ShorthandRefused { message } => {
                    assert!(message.contains("explicit Gate 1 hash"), "{message}");
                }
                other => panic!("{line:?}: {other:?}"),
            }
        }
        match handle_gate_one_input("", "", Some(HASH), true, true, false) {
            GateOneInput::EmptyRefused { message } => {
                assert!(
                    message.contains("full Gate 1 confirmation hash"),
                    "{message}"
                );
                assert!(!message.contains("`y`, `yes`"), "{message}");
            }
            other => panic!("{other:?}"),
        }
        match handle_gate_one_input("", "", Some(HASH), false, false, false) {
            GateOneInput::EmptyRefused { message } => {
                assert!(message.contains("explicit Gate 1 hash"), "{message}");
                assert!(!message.contains("`y`, `yes`"), "{message}");
            }
            other => panic!("{other:?}"),
        }
        match handle_gate_one_input("", "", Some(HASH), false, true, false) {
            GateOneInput::EmptyRefused { message } => {
                assert!(message.contains("`y`, `yes`, or `/confirm`"), "{message}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn gate_one_input_other_for_mixed_text_and_cancel_for_cancel_shorthands() {
        for line in ["yes, also add tests", "plain request"] {
            assert_eq!(
                handle_gate_one_input(line, line, Some(HASH), false, true, false),
                GateOneInput::Other,
                "{line:?}"
            );
        }
        for line in ["n", "no", "/cancel"] {
            assert_eq!(
                handle_gate_one_input(line, line, Some(HASH), false, true, false),
                GateOneInput::Cancel,
                "{line:?}"
            );
        }
    }
}
