//! Shell glob pattern matching for the container workspace scope.

use std::path::{Component, Path, PathBuf};

/// The most existing entries one pattern may select.
const MAX_EXISTING_MATCHES: usize = 4096;

pub(crate) fn contains_pattern(value: &str) -> bool {
    value
        .chars()
        .any(|ch| matches!(ch, '*' | '?' | '[' | ']' | '{' | '}'))
}

fn components_of_path(path: &Path) -> Vec<String> {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(value) => Some(value.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect()
}

pub(crate) fn pattern_components(pattern: &str) -> Vec<String> {
    pattern
        .trim_start_matches('/')
        .split('/')
        .filter(|segment| !segment.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

pub(crate) fn path_components(path: &Path) -> Vec<String> {
    components_of_path(path)
}

/// Shell glob matching for one path component. A leading dot is matched only by
/// a literal leading dot.
pub(crate) fn component_matches(pattern: &str, name: &str) -> bool {
    if name.starts_with('.') && !pattern.starts_with('.') {
        return false;
    }
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    component_matches_at(&pattern, &name)
}

fn component_matches_at(pattern: &[char], name: &[char]) -> bool {
    if pattern.is_empty() {
        return name.is_empty();
    }
    match pattern[0] {
        '*' => {
            for skip in 0..=name.len() {
                if component_matches_at(&pattern[1..], &name[skip..]) {
                    return true;
                }
            }
            false
        }
        '?' => !name.is_empty() && component_matches_at(&pattern[1..], &name[1..]),
        '[' => match match_class(&pattern[1..], name.first().copied()) {
            Some((matched, consumed)) => {
                matched && component_matches_at(&pattern[1 + consumed..], &name[1..])
            }
            None => {
                !name.is_empty()
                    && name[0] == '['
                    && component_matches_at(&pattern[1..], &name[1..])
            }
        },
        '\\' => {
            let next = pattern.get(1).copied();
            match (next, name.first()) {
                (Some(expected), Some(actual)) if expected == *actual => {
                    component_matches_at(&pattern[2..], &name[1..])
                }
                (None, Some(actual)) if actual == &'\\' => {
                    component_matches_at(&pattern[1..], &name[1..])
                }
                _ => false,
            }
        }
        literal => {
            name.first().is_some_and(|actual| *actual == literal)
                && component_matches_at(&pattern[1..], &name[1..])
        }
    }
}

fn match_class(pattern: &[char], candidate: Option<char>) -> Option<(bool, usize)> {
    let mut index = 0usize;
    let negate = matches!(pattern.first(), Some('!' | '^'));
    if negate {
        index += 1;
    }
    let mut matched = false;
    let mut any = false;
    while let Some(&ch) = pattern.get(index) {
        if ch == ']' && any {
            let result = if negate { !matched } else { matched };
            let Some(candidate) = candidate else {
                return Some((false, index + 1));
            };
            return Some((result && candidate != '/', index + 1));
        }
        any = true;
        if let (Some(&end), Some(&next)) = (pattern.get(index + 1), pattern.get(index + 2))
            && end == '-'
        {
            if let Some(candidate) = candidate
                && (ch..=next).contains(&candidate)
            {
                matched = true;
            }
            index += 3;
            continue;
        }
        if candidate.is_some_and(|candidate| candidate == ch) {
            matched = true;
        }
        index += 1;
    }
    None
}

/// Expand an existing filesystem pattern for the three name rules. Returns an
/// empty set when nothing exists, and `None` when more than
/// [`MAX_EXISTING_MATCHES`] entries match, so no caller judges a cut list.
pub(crate) fn expand_existing_matches(pattern: &Path) -> Option<Vec<PathBuf>> {
    let components = path_components(pattern);
    if components.is_empty() {
        return Some(Vec::new());
    }
    let mut current = vec![PathBuf::from("/")];
    for component in components {
        let mut next = Vec::new();
        let pattern_component = component.as_str();
        if contains_pattern(pattern_component) {
            for directory in &current {
                let Ok(entries) = std::fs::read_dir(directory) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    let Some(name) = name.to_str() else {
                        continue;
                    };
                    if component_matches(pattern_component, name) {
                        next.push(entry.path());
                    }
                    if next.len() > MAX_EXISTING_MATCHES {
                        return None;
                    }
                }
            }
        } else {
            for directory in &current {
                let candidate = directory.join(pattern_component);
                if std::fs::symlink_metadata(&candidate).is_ok() {
                    next.push(candidate);
                }
            }
        }
        if next.is_empty() {
            return Some(Vec::new());
        }
        next.sort();
        next.dedup();
        current = next;
    }
    Some(current)
}
