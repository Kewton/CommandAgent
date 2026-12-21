//! Read-only command forms allowed for a session's saved Bash output
//! (Issue #1416).

use std::path::{Component, Path, PathBuf};

pub(super) const SPILL_READ_ONLY_REASON: &str = "saved command output is read-only: use cat, head, tail, sed -n 'A,Bp', grep or wc, optionally joined by |";

#[derive(Debug, Clone)]
struct Word {
    text: String,
    quoted: bool,
}

pub(super) fn targets_session_dirs(path: &str, canonical_dirs: &[PathBuf]) -> bool {
    if canonical_dirs.is_empty() {
        return false;
    }
    for candidate in compare_candidates(path) {
        let comparable = canonical_for_compare(Path::new(candidate));
        if canonical_dirs.iter().any(|dir| {
            comparable == *dir
                || comparable.starts_with(dir)
                || dir
                    .parent()
                    .is_some_and(|session| comparable.starts_with(session))
        }) {
            return true;
        }
    }
    false
}

fn compare_candidates(path: &str) -> Vec<&str> {
    let mut candidates = Vec::new();
    if Path::new(path).is_absolute() {
        candidates.push(path);
        return candidates;
    }
    if let Some(first) = path.find('/') {
        candidates.push(&path[first..]);
    }
    for (index, choice) in path.char_indices() {
        if matches!(choice, '=' | ':' | ',') {
            let next = index + choice.len_utf8();
            if path.as_bytes().get(next) == Some(&b'/') {
                candidates.push(&path[next..]);
            }
        }
    }
    candidates
}

fn canonical_for_compare(path: &Path) -> PathBuf {
    let mut base = PathBuf::new();
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => base.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if missing.pop().is_none() {
                    base.pop();
                }
            }
            Component::Normal(name) => {
                if missing.is_empty() {
                    let candidate = base.join(name);
                    if let Ok(canonical) = candidate.canonicalize() {
                        base = canonical;
                        continue;
                    }
                }
                missing.push(name.to_os_string());
            }
        }
    }
    for component in missing {
        base.push(component);
    }
    base
}

pub(super) fn command_mentions_session_dir(command: &str, session_dirs: &[PathBuf]) -> bool {
    if session_dirs.is_empty() {
        return false;
    }
    let cleaned = clean_spill_text(command);
    session_dirs.iter().any(|session| {
        let needle = clean_spill_text(&session.to_string_lossy());
        contains_path_token(&cleaned, &needle)
    })
}

fn clean_spill_text(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    let mut removed = String::with_capacity(value.len());
    let mut index = 0usize;
    while index < chars.len() {
        match chars[index] {
            '\\' => {
                if chars.get(index + 1) == Some(&'\n') {
                    index += 2;
                } else if chars.get(index + 1) == Some(&'\r') && chars.get(index + 2) == Some(&'\n')
                {
                    index += 3;
                } else {
                    index += 1;
                }
            }
            '\'' | '"' => index += 1,
            other => {
                removed.push(other);
                index += 1;
            }
        }
    }
    normalize_spill_slashes(&removed)
}

fn normalize_spill_slashes(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    let mut out = String::with_capacity(value.len());
    let mut index = 0usize;
    while index < chars.len() {
        if chars[index] == '/' {
            index += 1;
            loop {
                while index < chars.len() && chars[index] == '/' {
                    index += 1;
                }
                if chars.get(index) == Some(&'.') && chars.get(index + 1) == Some(&'/') {
                    index += 2;
                    continue;
                }
                break;
            }
            out.push('/');
        } else {
            out.push(chars[index]);
            index += 1;
        }
    }
    out
}

fn contains_path_token(text: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let mut search_from = 0usize;
    loop {
        let Some(relative) = text.get(search_from..).and_then(|rest| rest.find(needle)) else {
            return false;
        };
        let start = search_from + relative;
        let end = start + needle.len();
        let continues = text
            .get(end..)
            .and_then(|rest| rest.chars().next())
            .is_some_and(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.'));
        if !continues {
            return true;
        }
        search_from = end;
    }
}

pub(super) fn allows(command: &str, root: &Path) -> bool {
    let normalized = super::strip_workspace_root_cd_prefix(command, root)
        .map(|normalization| normalization.normalized_command)
        .unwrap_or_else(|| command.to_string());
    let Some(stages) = lex_pipeline(&normalized) else {
        return false;
    };
    !stages.is_empty() && stages.iter().all(|stage| valid_stage(stage))
}

fn lex_pipeline(command: &str) -> Option<Vec<Vec<Word>>> {
    let chars: Vec<char> = command.chars().collect();
    let mut stages: Vec<Vec<Word>> = Vec::new();
    let mut current: Vec<Word> = Vec::new();
    let mut word: Option<Word> = None;
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        match ch {
            '\n' | '\r' => return None,
            '\'' => {
                let entry = word.get_or_insert(Word {
                    text: String::new(),
                    quoted: false,
                });
                entry.quoted = true;
                index += 1;
                let mut closed = false;
                while index < chars.len() {
                    let inner = chars[index];
                    if inner == '\'' {
                        index += 1;
                        closed = true;
                        break;
                    }
                    if inner.is_control() {
                        return None;
                    }
                    entry.text.push(inner);
                    index += 1;
                }
                if !closed {
                    return None;
                }
            }
            '"' => {
                let entry = word.get_or_insert(Word {
                    text: String::new(),
                    quoted: false,
                });
                entry.quoted = true;
                index += 1;
                let mut closed = false;
                while index < chars.len() {
                    let inner = chars[index];
                    match inner {
                        '"' => {
                            index += 1;
                            closed = true;
                            break;
                        }
                        '$' | '`' => return None,
                        '\\' => {
                            index += 1;
                            let next = chars.get(index).copied()?;
                            if next.is_control() || matches!(next, '$' | '`' | '"' | '\\') {
                                return None;
                            }
                            entry.text.push('\\');
                            entry.text.push(next);
                            index += 1;
                        }
                        other => {
                            if other.is_control() {
                                return None;
                            }
                            entry.text.push(other);
                            index += 1;
                        }
                    }
                }
                if !closed {
                    return None;
                }
            }
            '|' => {
                if chars.get(index + 1).copied() == Some('|') {
                    return None;
                }
                if let Some(entry) = word.take() {
                    current.push(entry);
                }
                if current.is_empty() {
                    return None;
                }
                stages.push(std::mem::take(&mut current));
                index += 1;
            }
            ';' | '&' | '<' | '>' | '$' | '`' | '(' | ')' | '{' | '}' | '#' | '~' | '*' | '?'
            | '[' | '\\' => return None,
            _ if matches!(ch, ' ' | '\t') => {
                if let Some(entry) = word.take() {
                    current.push(entry);
                }
                index += 1;
            }
            other => {
                if ch == '-' && word.is_none() && chars.get(index + 1).copied() == Some('-') {
                    return None;
                }
                if ch.is_control() || ch.is_whitespace() {
                    return None;
                }
                let entry = word.get_or_insert(Word {
                    text: String::new(),
                    quoted: false,
                });
                entry.text.push(other);
                index += 1;
            }
        }
    }
    if let Some(entry) = word.take() {
        current.push(entry);
    }
    if current.is_empty() {
        return None;
    }
    stages.push(current);
    Some(stages)
}

fn valid_stage(stage: &[Word]) -> bool {
    let Some(command) = stage.first() else {
        return false;
    };
    if command.quoted {
        return false;
    }
    let args = &stage[1..];
    match command.text.as_str() {
        "cat" => valid_cat(args),
        "head" => valid_head(args),
        "tail" => valid_tail(args),
        "sed" => valid_sed(args),
        "grep" => valid_grep(args),
        "wc" => valid_wc(args),
        _ => false,
    }
}

fn is_digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

fn is_plus_count(value: &str) -> bool {
    match value.strip_prefix('+') {
        Some(rest) => is_digits(rest),
        None => is_digits(value),
    }
}

fn valid_cat(args: &[Word]) -> bool {
    for arg in args {
        if let Some(flags) = arg.text.strip_prefix('-')
            && (flags.is_empty() || !flags.chars().all(|ch| matches!(ch, 'n' | 'b' | 's')))
        {
            return false;
        }
    }
    true
}

fn valid_head(args: &[Word]) -> bool {
    let mut index = 0usize;
    while index < args.len() {
        let text = args[index].text.as_str();
        if let Some(rest) = text.strip_prefix('-') {
            if rest.is_empty() {
                return false;
            }
            if rest == "n" || rest == "c" {
                index += 1;
                let Some(value) = args.get(index) else {
                    return false;
                };
                if !is_digits(&value.text) {
                    return false;
                }
            } else if let Some(value) = rest.strip_prefix('n') {
                if !is_digits(value) {
                    return false;
                }
            } else if let Some(value) = rest.strip_prefix('c') {
                if !is_digits(value) {
                    return false;
                }
            } else if !is_digits(rest) {
                return false;
            }
        }
        index += 1;
    }
    true
}

fn valid_tail(args: &[Word]) -> bool {
    let mut index = 0usize;
    while index < args.len() {
        let text = args[index].text.as_str();
        if let Some(rest) = text.strip_prefix('-') {
            if rest.is_empty() {
                return false;
            }
            if rest == "n" || rest == "c" {
                index += 1;
                let Some(value) = args.get(index) else {
                    return false;
                };
                if !is_plus_count(&value.text) {
                    return false;
                }
            } else if let Some(value) = rest.strip_prefix('n') {
                if !is_plus_count(value) {
                    return false;
                }
            } else if let Some(value) = rest.strip_prefix('c') {
                if !is_plus_count(value) {
                    return false;
                }
            } else if !is_digits(rest) {
                return false;
            }
        }
        index += 1;
    }
    true
}

fn valid_sed(args: &[Word]) -> bool {
    let mut seen_n = false;
    let mut script: Option<&str> = None;
    for arg in args {
        let text = arg.text.as_str();
        if text.starts_with('-') {
            if text != "-n" {
                return false;
            }
            seen_n = true;
        } else if script.is_none() {
            script = Some(text);
        }
    }
    let Some(script) = script else {
        return false;
    };
    seen_n && valid_sed_script(script)
}

fn valid_sed_script(script: &str) -> bool {
    script
        .split(';')
        .all(|part| !part.is_empty() && valid_sed_part(part))
}

fn valid_sed_part(part: &str) -> bool {
    let bytes = part.as_bytes();
    let mut pos = 0usize;
    let consume_digits = |pos: &mut usize| -> bool {
        let start = *pos;
        while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
            *pos += 1;
        }
        *pos > start
    };
    let first_dollar = bytes.first() == Some(&b'$');
    if first_dollar {
        pos += 1;
    } else if !consume_digits(&mut pos) {
        return false;
    }
    if bytes.get(pos) == Some(&b',') {
        if first_dollar {
            return false;
        }
        pos += 1;
        if bytes.get(pos) == Some(&b'$') {
            pos += 1;
        } else if !consume_digits(&mut pos) {
            return false;
        }
    }
    bytes.get(pos) == Some(&b'p') && pos + 1 == bytes.len()
}

fn valid_grep(args: &[Word]) -> bool {
    let mut index = 0usize;
    while index < args.len() {
        let text = args[index].text.as_str();
        if let Some(rest) = text.strip_prefix('-') {
            if rest.is_empty() || rest.starts_with('-') {
                return false;
            }
            for (offset, ch) in rest.char_indices() {
                match ch {
                    'n' | 'i' | 'o' | 'c' | 'E' | 'F' | 'v' | 'w' | 'x' | 'h' | 'H' | 'l' | 'L'
                    | 'q' | 's' | 'a' => {}
                    'A' | 'B' | 'C' | 'm' => {
                        let after = &rest[offset + ch.len_utf8()..];
                        if after.is_empty() {
                            index += 1;
                            let Some(value) = args.get(index) else {
                                return false;
                            };
                            if !is_digits(&value.text) {
                                return false;
                            }
                        } else if !is_digits(after) {
                            return false;
                        }
                        break;
                    }
                    'e' => {
                        let after = &rest[offset + ch.len_utf8()..];
                        if after.is_empty() {
                            index += 1;
                            if args.get(index).is_none() {
                                return false;
                            }
                        }
                        break;
                    }
                    _ => return false,
                }
            }
        }
        index += 1;
    }
    true
}

fn valid_wc(args: &[Word]) -> bool {
    for arg in args {
        if arg.text.starts_with('-') && !matches!(arg.text.as_str(), "-l" | "-c" | "-w" | "-m") {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::{canonical_for_compare, targets_session_dirs};
    use std::fs;

    #[test]
    fn issue1416_dotdot_after_missing_dir_compares_under_saved_dir() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("s/sess");
        let bash = session.join("bash");
        fs::create_dir_all(&bash).unwrap();
        fs::write(bash.join("001-stdout.log"), "alpha").unwrap();
        let canonical_bash = bash.canonicalize().unwrap();
        let canonical_session = session.canonicalize().unwrap();
        let dirs = vec![canonical_bash.clone()];

        let nested = session.join("new/../bash/001-stdout.log");
        assert_eq!(
            canonical_for_compare(&nested),
            canonical_bash.join("001-stdout.log")
        );
        assert!(targets_session_dirs(&nested.to_string_lossy(), &dirs));

        let deeper = session.join("new/deeper/../../bash/002-stdout.log");
        assert_eq!(
            canonical_for_compare(&deeper),
            canonical_bash.join("002-stdout.log")
        );
        assert!(targets_session_dirs(&deeper.to_string_lossy(), &dirs));

        let missing_file = session.join("new/../bash/missing.log");
        assert_eq!(
            canonical_for_compare(&missing_file),
            canonical_bash.join("missing.log")
        );
        assert!(targets_session_dirs(&missing_file.to_string_lossy(), &dirs));

        let session_itself = session.join("new/..");
        assert_eq!(canonical_for_compare(&session_itself), canonical_session);
        assert!(targets_session_dirs(
            &session_itself.to_string_lossy(),
            &dirs
        ));

        let session_descendant = session.join("new");
        assert!(targets_session_dirs(
            &session_descendant.to_string_lossy(),
            &dirs
        ));
        let prefix_other = temp.path().join("s/sess2/x");
        assert!(!targets_session_dirs(
            &prefix_other.to_string_lossy(),
            &dirs
        ));
        let s_parent = temp.path().join("s/new/..");
        assert!(!targets_session_dirs(&s_parent.to_string_lossy(), &dirs));
        let other = temp.path().join("s/other/bash/001-stdout.log");
        assert!(!targets_session_dirs(&other.to_string_lossy(), &dirs));
    }
}
