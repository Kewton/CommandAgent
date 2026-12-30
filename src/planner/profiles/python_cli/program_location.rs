//! Single decision point for the python-cli program location (Issue #1541).
//!
//! The location comes from the user's request and the existing project only: an
//! explicit Python file name in the request, then the existing project's
//! identity, then the default. Host guidance text, phase tasks and examples are
//! never a source. Ambiguous request text, a conflicting name or several
//! existing programs return a correction instead of choosing a winner.

use std::fmt;
use std::path::{Component, Path};

pub(crate) const DEFAULT_PACKAGE: &str = "app";

const GOAL_HEADER: &str = "Original ultra goal:";
const ENVELOPE_FIELDS: [&str; 5] = [
    "Profile: ",
    "Style: ",
    "Intent: ",
    "Phase id: ",
    "Phase task: ",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramLocation {
    pub package: String,
    pub entrypoint: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CorrectionKind {
    AmbiguousRequest,
    MultipleRequestNames,
    RequestExistingConflict,
    MultipleExistingEntries,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorrectionNeeded {
    reason: String,
    kind: CorrectionKind,
}

impl CorrectionNeeded {
    fn new(kind: CorrectionKind, reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            kind,
        }
    }

    pub fn reason(&self) -> &str {
        &self.reason
    }

    pub fn is_multiple_existing_entries(&self) -> bool {
        self.kind == CorrectionKind::MultipleExistingEntries
    }
}

impl fmt::Display for CorrectionNeeded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for CorrectionNeeded {}

/// The user's request text, either a plain goal or the goal slice of a phase
/// prompt envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestText<'a> {
    Plain(&'a str),
    Phase { goal: &'a str, phase_id: &'a str },
}

impl<'a> RequestText<'a> {
    pub fn goal(self) -> &'a str {
        match self {
            Self::Plain(goal) | Self::Phase { goal, .. } => goal,
        }
    }

    pub fn phase_id(self) -> Option<&'a str> {
        match self {
            Self::Phase { phase_id, .. } => Some(phase_id),
            Self::Plain(_) => None,
        }
    }
}

/// Parses a request. Plain goals stay intact. Text carrying a line-start
/// `Original ultra goal:` header must be one structurally valid phase prompt
/// envelope; several, partial or competing headers need a correction.
pub fn parse_request_text(text: &str) -> Result<RequestText<'_>, CorrectionNeeded> {
    let headers = line_start_goal_headers(text);
    if headers.is_empty() {
        return Ok(RequestText::Plain(text));
    }
    if headers.len() > 1 {
        return Err(CorrectionNeeded::new(
            CorrectionKind::AmbiguousRequest,
            format!(
                "python-cli program location is ambiguous: found {} competing \"Original ultra goal:\" headers; ask for a correction",
                headers.len()
            ),
        ));
    }
    parse_phase_envelope(text, headers[0])
}

fn line_start_goal_headers(text: &str) -> Vec<usize> {
    let mut headers = Vec::new();
    let mut offset = 0usize;
    for line in text.split_inclusive('\n') {
        let content = line.trim_end_matches(['\n', '\r']);
        if content.starts_with(GOAL_HEADER) {
            headers.push(offset);
        }
        offset += line.len();
    }
    headers
}

fn partial_envelope() -> CorrectionNeeded {
    CorrectionNeeded::new(
        CorrectionKind::AmbiguousRequest,
        "python-cli program location is ambiguous: the phase prompt \"Original ultra goal:\" envelope is incomplete or malformed; ask for a correction",
    )
}

fn parse_phase_envelope(text: &str, offset: usize) -> Result<RequestText<'_>, CorrectionNeeded> {
    let rest = &text[offset..];
    let after_header = rest
        .strip_prefix(GOAL_HEADER)
        .ok_or_else(partial_envelope)?;
    let goal_tail = after_header
        .strip_prefix(' ')
        .ok_or_else(partial_envelope)?;
    let profile_rel = goal_tail.find("\nProfile: ").ok_or_else(partial_envelope)?;
    let goal = goal_tail[..profile_rel]
        .strip_suffix('\r')
        .unwrap_or(&goal_tail[..profile_rel]);
    let mut fields = &goal_tail[profile_rel + 1..];
    let mut phase_id = "";
    for prefix in ENVELOPE_FIELDS {
        let value_rest = fields.strip_prefix(prefix).ok_or_else(partial_envelope)?;
        let (value, remainder) = split_field_line(value_rest);
        if value.trim().is_empty() {
            return Err(partial_envelope());
        }
        if prefix == "Phase id: " {
            phase_id = value.trim();
        }
        fields = remainder;
    }
    Ok(RequestText::Phase { goal, phase_id })
}

fn split_field_line(rest: &str) -> (&str, &str) {
    let (line, remainder) = match rest.split_once('\n') {
        Some((line, remainder)) => (line, remainder),
        None => (rest, ""),
    };
    (line.strip_suffix('\r').unwrap_or(line), remainder)
}

pub fn request_goal(text: &str) -> Result<&str, CorrectionNeeded> {
    Ok(parse_request_text(text)?.goal())
}

pub fn phase_id(text: &str) -> Option<&str> {
    parse_request_text(text)
        .ok()
        .and_then(RequestText::phase_id)
}

/// An explicit Python file name from the request, or a correction when the
/// request names more than one different program.
pub fn requested_package(request: &str) -> Result<Option<String>, CorrectionNeeded> {
    let goal = request_goal(request)?;
    requested_package_in_goal(goal)
}

/// Packages named by an already-extracted goal slice.
pub(crate) fn requested_package_in_goal(goal: &str) -> Result<Option<String>, CorrectionNeeded> {
    let packages = requested_packages(goal);
    match packages.as_slice() {
        [] => Ok(None),
        [package] => Ok(Some(package.clone())),
        many => Err(CorrectionNeeded::new(
            CorrectionKind::MultipleRequestNames,
            format!(
                "python-cli program location is ambiguous: the request names {} different Python programs ({}); ask for a correction instead of choosing one",
                many.len(),
                many.join(", ")
            ),
        )),
    }
}

/// Backwards-compatible single-package lookup used for host guidance text.
pub fn explicit_goal_package(request: &str) -> Option<String> {
    requested_package(request).ok().flatten()
}

fn requested_packages(goal: &str) -> Vec<String> {
    let mut packages = Vec::new();
    for token in goal.split(|ch: char| {
        !(ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | '/' | '\\'))
    }) {
        if let Some(package) = package_from_python_path(token)
            && !packages.contains(&package)
        {
            packages.push(package);
        }
    }
    packages
}

fn package_from_python_path(token: &str) -> Option<String> {
    let mut token = token;
    while let Some(rest) = token.strip_prefix("./") {
        token = rest;
    }
    let token = token.trim_matches('.');
    if token.is_empty()
        || token.contains(['<', '>'])
        || !token
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | '/' | '\\'))
    {
        return None;
    }
    let normalized = token.replace('\\', "/");
    let path = Path::new(&normalized);
    if !path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("py"))
    {
        return None;
    }
    let file_name = path.file_name()?.to_str()?.to_ascii_lowercase();
    if matches!(file_name.as_str(), "setup.py" | "conftest.py")
        || file_name.starts_with("test_")
        || file_name.ends_with("_test.py")
    {
        return None;
    }
    let dirs = path_dirs(path)?;
    if dirs.iter().any(|dir| dir.eq_ignore_ascii_case("tests")) {
        return None;
    }
    let stem = path.file_stem()?.to_str()?;
    let candidate = if dirs
        .first()
        .is_some_and(|dir| dir.eq_ignore_ascii_case("src"))
        && dirs.len() >= 2
    {
        dirs[1].as_str()
    } else if stem.eq_ignore_ascii_case("main") || stem.eq_ignore_ascii_case("__main__") {
        let parent = dirs.last()?;
        (!parent.eq_ignore_ascii_case("src")).then_some(parent.as_str())?
    } else {
        stem
    };
    let package = python_package_from_project_name(candidate);
    safe_python_package_name(&package).then_some(package)
}

fn path_dirs(path: &Path) -> Option<Vec<String>> {
    let mut dirs = Vec::new();
    for component in path.parent()?.components() {
        match component {
            Component::Normal(part) => dirs.push(part.to_str()?.to_string()),
            Component::CurDir | Component::RootDir => {}
            _ => return None,
        }
    }
    Some(dirs)
}

/// Decides the program location from the user's request and the existing
/// project. The explicit request name wins; a conflict with an existing entry
/// asks for a correction instead of picking a winner.
pub fn resolve(root: &Path, request: &str) -> Result<ProgramLocation, CorrectionNeeded> {
    let requested = requested_package(request)?;
    let existing = existing_src_packages(root);
    let package = match requested {
        Some(requested) => {
            if !existing.is_empty() && !existing.contains(&requested) {
                return Err(conflict_message(&requested, &existing));
            }
            requested
        }
        None => match existing.len() {
            0 => pyproject_name(root)
                .map(|name| python_package_from_project_name(&name))
                .filter(|package| safe_python_package_name(package))
                .unwrap_or_else(|| DEFAULT_PACKAGE.to_string()),
            1 => existing[0].clone(),
            _ => return Err(multiple_entries_message(&existing)),
        },
    };
    let entrypoint = if root.join(format!("src/{package}/main.py")).is_file()
        || !root.join(format!("src/{package}/__main__.py")).is_file()
    {
        format!("src/{package}/main.py")
    } else {
        format!("src/{package}/__main__.py")
    };
    Ok(ProgramLocation {
        entrypoint,
        package,
    })
}

/// Existing `src/<package>/main.py` packages, sorted for a stable message. No
/// caller chooses the first one as a program location.
pub fn existing_src_packages(root: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(root.join("src")) else {
        return Vec::new();
    };
    let mut packages = entries
        .flatten()
        .filter(|entry| {
            entry.path().join("main.py").is_file() || entry.path().join("__main__.py").is_file()
        })
        .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
        .collect::<Vec<_>>();
    packages.sort();
    packages
}

pub fn multiple_entries_message(packages: &[String]) -> CorrectionNeeded {
    let entries = packages
        .iter()
        .map(|package| format!("src/{package}/main.py"))
        .collect::<Vec<_>>()
        .join(", ");
    CorrectionNeeded::new(
        CorrectionKind::MultipleExistingEntries,
        format!(
            "python-cli program location is ambiguous: the workspace has {} src/<package>/main.py entries ({entries}). The host does not choose one or delete files. Keep one src/<package>/main.py, remove or rename the others, then rerun; ask for a correction if you want the host to keep a specific program.",
            packages.len()
        ),
    )
}

pub(crate) fn conflict_reason(requested: &str, existing: &[String]) -> String {
    conflict_message(requested, existing).reason().to_string()
}

fn conflict_message(requested: &str, existing: &[String]) -> CorrectionNeeded {
    if existing.len() == 1 {
        return CorrectionNeeded::new(
            CorrectionKind::RequestExistingConflict,
            format!(
                "python-cli entry identity is ambiguous: the original goal names src/{requested}/main.py, but the workspace's only entry is src/{}/main.py. The host does not rename, replace, move or delete either entry, and a second main.py would break the single-entry contract.",
                existing[0]
            ),
        );
    }
    let entries = existing
        .iter()
        .map(|package| format!("src/{package}/main.py"))
        .collect::<Vec<_>>()
        .join(", ");
    CorrectionNeeded::new(
        CorrectionKind::RequestExistingConflict,
        format!(
            "python-cli entry identity is ambiguous: the original goal names src/{requested}/main.py, but the workspace's entries are {entries}. The host does not rename, replace, move or delete any entry, and a second main.py would break the single-entry contract."
        ),
    )
}

fn pyproject_name(root: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(root.join("pyproject.toml")).ok()?;
    let mut in_project = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_project = trimmed == "[project]";
            continue;
        }
        if in_project
            && trimmed.starts_with("name")
            && let Some((_, value)) = trimmed.split_once('=')
        {
            let name = value.trim().trim_matches('"').trim_matches('\'');
            if !name.is_empty() {
                return Some(name.to_string());
            }
        }
    }
    None
}

pub fn python_package_from_project_name(name: &str) -> String {
    let mut out = name
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect::<String>();
    if out.chars().next().is_some_and(|ch| ch.is_ascii_digit()) {
        out.insert(0, '_');
    }
    if out.is_empty() {
        DEFAULT_PACKAGE.to_string()
    } else {
        out
    }
}

pub fn safe_python_package_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        && !name.chars().next().is_some_and(|ch| ch.is_ascii_digit())
}
