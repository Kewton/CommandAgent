//! Shared extraction of a YAML plan body from a model reply.

/// Return the YAML body of a plan reply.
///
/// A host-rendered plan already starts with a top-level YAML key (possibly
/// after comment lines), so it is returned unchanged even when its quoted
/// scalars contain Markdown code fences. Otherwise a fence that starts a line
/// is treated as an outer wrapper: the first one opens it and the last one
/// closes it, so fences inside a YAML block scalar stay part of the body.
pub(crate) fn extract_yaml(text: &str) -> &str {
    if starts_with_top_level_key(text) {
        return text;
    }
    let Some(open) = first_fence_start(text) else {
        return text;
    };
    let after_open = &text[open + 3..];
    let after_open = after_open.strip_prefix("yaml").unwrap_or(after_open);
    match last_fence_start(after_open) {
        Some(close) => &after_open[..close],
        None => text,
    }
}

fn starts_with_top_level_key(text: &str) -> bool {
    for raw in text.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        return is_top_level_key(raw);
    }
    false
}

fn is_top_level_key(line: &str) -> bool {
    let Some((key, _)) = line.split_once(':') else {
        return false;
    };
    let mut chars = key.chars();
    matches!(chars.next(), Some(first) if first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

fn first_fence_start(text: &str) -> Option<usize> {
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        if let Some(fence) = fence_offset(line) {
            return Some(offset + fence);
        }
        offset += line.len();
    }
    None
}

fn last_fence_start(text: &str) -> Option<usize> {
    let mut offset = 0;
    let mut found = None;
    for line in text.split_inclusive('\n') {
        if let Some(fence) = fence_offset(line) {
            found = Some(offset + fence);
        }
        offset += line.len();
    }
    found
}

fn fence_offset(line: &str) -> Option<usize> {
    let trimmed = line.trim_start();
    trimmed
        .starts_with("```")
        .then_some(line.len() - trimmed.len())
}

#[cfg(test)]
mod tests {
    use super::extract_yaml;

    #[test]
    fn host_rendered_plan_with_fences_inside_quoted_lines_is_not_unwrapped() {
        let text = "# Recovery diff summary\n# anvil-recovery-ultra-plan\nrecovery_original_goal: \"a\\r\\n```\\r\\n```\"\ngoal: \"b\\r\\n```\\r\\n```\"\nphases:\n  - id: \"p\"\n    prompt: \"c\"\n";
        assert_eq!(extract_yaml(text), text);
    }

    #[test]
    fn outer_fence_is_unwrapped_and_inner_fences_stay_in_the_body() {
        let text = "Here is the plan:\n```yaml\ngoal: \"x\"\nnotes: |\n  ```\n  code\n  ```\nphases:\n  - id: p\n```\nDone.\n";
        assert_eq!(
            extract_yaml(text),
            "\ngoal: \"x\"\nnotes: |\n  ```\n  code\n  ```\nphases:\n  - id: p\n"
        );
    }

    #[test]
    fn plain_reply_without_a_wrapper_is_returned_unchanged() {
        let text = "Here is the plan:\ngoal: \"x\"\n";
        assert_eq!(extract_yaml(text), text);
    }

    #[test]
    fn unclosed_fence_is_returned_unchanged() {
        let text = "```yaml\ngoal: \"x\"\n";
        assert_eq!(extract_yaml(text), text);
    }
}
