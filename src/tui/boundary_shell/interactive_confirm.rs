#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmInput {
    Confirm,
    Cancel,
    EmptyRefused,
    ShorthandRefused(String),
    Other,
}

pub fn classify(line: &str, awaiting: bool, strict: bool, is_tty: bool) -> ConfirmInput {
    if !awaiting {
        return ConfirmInput::Other;
    }
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return ConfirmInput::EmptyRefused;
    }
    let lowered = trimmed.to_ascii_lowercase();
    if is_shorthand_confirm(&lowered) {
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

fn is_shorthand_confirm(lowered: &str) -> bool {
    matches!(lowered, "y" | "yes" | "/confirm")
}

fn is_shorthand_cancel(lowered: &str) -> bool {
    matches!(lowered, "n" | "no" | "/cancel")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_awaiting_input_is_never_shorthand() {
        for line in ["y", "yes", "/confirm", "n", "no", "/cancel", "", "  "] {
            assert_eq!(
                classify(line, false, false, true),
                ConfirmInput::Other,
                "{line:?}"
            );
            assert_eq!(
                classify(line, false, true, false),
                ConfirmInput::Other,
                "{line:?}"
            );
        }
    }

    #[test]
    fn interactive_tty_confirms_only_exact_trimmed_shorthands() {
        for line in ["y", "Y", "  yes ", "YES", "/confirm", "  /CONFIRM\t"] {
            assert_eq!(
                classify(line, true, false, true),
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
                classify(line, true, false, true),
                ConfirmInput::Other,
                "{line:?}"
            );
        }
    }

    #[test]
    fn interactive_tty_discards_only_exact_trimmed_cancel_shorthands() {
        for line in ["n", "N", " no ", "/cancel", " /CANCEL "] {
            assert_eq!(
                classify(line, true, false, true),
                ConfirmInput::Cancel,
                "{line:?}"
            );
        }
        for line in ["no thanks", "nope", "/cancel now"] {
            assert_eq!(
                classify(line, true, false, true),
                ConfirmInput::Other,
                "{line:?}"
            );
        }
    }

    #[test]
    fn awaiting_input_refuses_empty_enter() {
        for line in ["", "   ", "\t \r\n"] {
            assert_eq!(
                classify(line, true, false, true),
                ConfirmInput::EmptyRefused,
                "{line:?}"
            );
            assert_eq!(
                classify(line, true, true, false),
                ConfirmInput::EmptyRefused,
                "{line:?}"
            );
        }
    }

    #[test]
    fn strict_and_non_tty_refuse_confirm_shorthand_with_hash_guidance() {
        for line in ["y", "yes", "/confirm", " Y ", "/CONFIRM"] {
            match classify(line, true, true, true) {
                ConfirmInput::ShorthandRefused(reason) => {
                    assert!(
                        reason.contains("full Gate 1 confirmation hash"),
                        "{line:?}: {reason}"
                    );
                }
                other => panic!("{line:?}: {other:?}"),
            }
            match classify(line, true, false, false) {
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
                classify(line, true, true, true),
                ConfirmInput::Cancel,
                "{line:?}"
            );
            assert_eq!(
                classify(line, true, false, false),
                ConfirmInput::Cancel,
                "{line:?}"
            );
        }
    }
}
