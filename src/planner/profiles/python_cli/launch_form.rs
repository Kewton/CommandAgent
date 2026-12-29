//! Launch forms that start the resolved python-cli program (Issue #1559).
//!
//! One side-effect-free decision: given a line unchanged from a document, does
//! it start the resolved program? The program location is never re-decided from
//! the line; it comes from the single `program_location` decision.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::planner::profile::canonical_profile_name;
use crate::planner::repair::RepairContext;
use crate::planner::verify::VerificationReport;

use super::program_location::{self, ProgramLocation};

pub(crate) const CLI_INVOCATION_MISSING: &str = "cli_readme_structure:cli_invocation_missing";

const PYTHONPATH_ASSIGNMENTS: [&str; 2] = ["PYTHONPATH=src", "PYTHONPATH=./src"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LaunchProgram {
    pub location: ProgramLocation,
    pub console_scripts: Vec<String>,
}

impl LaunchProgram {
    pub(crate) fn load(root: &Path, location: ProgramLocation) -> Self {
        let console_scripts = console_scripts_for(root, &location);
        Self {
            location,
            console_scripts,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LaunchForm {
    /// The direct program path accepted before #1559.
    #[default]
    DirectPath,
    /// `PYTHONPATH=src python3 <path>`.
    EnvDirectPath,
    /// `python3 -m <module of the resolved path>`.
    Module,
    /// `PYTHONPATH=src python3 -m <module of the resolved path>`.
    EnvModule,
    /// A console script that `pyproject.toml` maps to the resolved module.
    ConsoleScript,
}

impl LaunchForm {
    pub(crate) fn is_new(self) -> bool {
        !matches!(self, Self::DirectPath)
    }
}

pub(crate) fn allowed_locations(
    root: &Path,
    profile: Option<&str>,
    goal: Option<&str>,
) -> Result<Vec<ProgramLocation>, String> {
    if profile.is_some_and(is_manifest_cli_profile) {
        return Ok(vec![entrypoint_location("cli/main.py")]);
    }
    let mut programs = Vec::new();
    if let Some(goal) = goal {
        let location =
            program_location::resolve(root, goal).map_err(|issue| issue.reason().to_string())?;
        programs.push(location);
    }
    if root.join("cli/main.py").is_file()
        && !programs
            .iter()
            .any(|location| location.entrypoint == "cli/main.py")
    {
        programs.push(entrypoint_location("cli/main.py"));
    }
    if programs.is_empty() {
        let location =
            program_location::resolve(root, "").map_err(|issue| issue.reason().to_string())?;
        programs.push(location);
    }
    Ok(programs)
}

fn is_manifest_cli_profile(profile: &str) -> bool {
    canonical_profile_name(profile) == "cli"
}

fn entrypoint_location(entrypoint: &str) -> ProgramLocation {
    let normalized = entrypoint.replace('\\', "/");
    let package = normalized
        .strip_prefix("src/")
        .unwrap_or(&normalized)
        .split('/')
        .next()
        .unwrap_or_default()
        .to_string();
    ProgramLocation {
        package,
        entrypoint: normalized,
    }
}

/// Decides whether `line` launches the resolved program. Side-effect free.
pub(crate) fn classify_line(
    line: &str,
    location: &ProgramLocation,
    console_scripts: &[String],
) -> Option<LaunchForm> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let command = trimmed.strip_prefix("$ ").unwrap_or(trimmed).trim();
    let words = command.split_whitespace().collect::<Vec<_>>();
    let first = *words.first()?;
    if console_scripts.iter().any(|script| script == first)
        && !words.get(1).is_some_and(|word| word.starts_with('='))
    {
        return Some(LaunchForm::ConsoleScript);
    }
    let mut environment = false;
    let mut index = 0;
    if is_environment_assignment(first) {
        if !PYTHONPATH_ASSIGNMENTS.contains(&first) {
            return None;
        }
        environment = true;
        index = 1;
    }
    if !matches!(words.get(index).copied(), Some("python" | "python3")) {
        return None;
    }
    index += 1;
    let mut module_form = false;
    let target = loop {
        let word = *words.get(index)?;
        index += 1;
        if word == "-m" {
            let module = *words.get(index)?;
            if module.starts_with('-') {
                return None;
            }
            module_form = true;
            break module;
        }
        if let Some(module) = attached_module_option(word) {
            module_form = true;
            break module;
        }
        if word.starts_with("-c") {
            return None;
        }
        if word.starts_with('-') {
            continue;
        }
        break word;
    };
    if module_form {
        let module = target.trim_matches(['`', '\'', '"']);
        return module_matches(location, module).then_some(if environment {
            LaunchForm::EnvModule
        } else {
            LaunchForm::Module
        });
    }
    if normalized_path(target) == normalized_path(&location.entrypoint) {
        return Some(if environment {
            LaunchForm::EnvDirectPath
        } else {
            LaunchForm::DirectPath
        });
    }
    None
}

fn is_environment_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn normalized_path(word: &str) -> String {
    word.trim_matches(['`', '\'', '"'])
        .trim_start_matches("./")
        .replace('\\', "/")
}

pub(crate) fn attached_module_option(word: &str) -> Option<&str> {
    word.strip_prefix("-m")
        .filter(|module| !module.is_empty() && !module.starts_with('-'))
}

pub(crate) fn module_matches(location: &ProgramLocation, module: &str) -> bool {
    let module = module.trim_matches(['`', '\'', '"']);
    if module == module_of(&location.entrypoint) {
        return true;
    }
    let package_main = location.entrypoint.replace('\\', "/");
    package_main
        .strip_prefix("src/")
        .and_then(|tail| tail.strip_suffix("/__main__.py"))
        == Some(module)
}

pub(crate) fn module_of(entrypoint: &str) -> String {
    let normalized = entrypoint.replace('\\', "/");
    let trimmed = normalized.trim_start_matches("./");
    let without_extension = trimmed.strip_suffix(".py").unwrap_or(trimmed);
    without_extension
        .strip_prefix("src/")
        .unwrap_or(without_extension)
        .replace('/', ".")
}

pub(crate) fn console_scripts_for(root: &Path, location: &ProgramLocation) -> Vec<String> {
    let Ok(raw) = std::fs::read_to_string(root.join("pyproject.toml")) else {
        return Vec::new();
    };
    let module = module_of(&location.entrypoint);
    let mut in_scripts = false;
    let mut scripts = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_scripts = trimmed.split('#').next().unwrap_or("").trim() == "[project.scripts]";
            continue;
        }
        if !in_scripts || trimmed.starts_with('#') {
            continue;
        }
        let Some((name, value)) = trimmed.split_once('=') else {
            continue;
        };
        let name = name.trim().trim_matches(|ch| ch == '"' || ch == '\'');
        let value = value
            .split('#')
            .next()
            .unwrap_or("")
            .trim()
            .trim_matches(|ch| ch == '"' || ch == '\'');
        let target_module = value.split(':').next().unwrap_or("").trim();
        if !name.is_empty() && target_module == module {
            scripts.push(name.to_string());
        }
    }
    scripts
}

/// Resolve one declared `[project.scripts]` name to its `(module, function)`
/// target structurally. Only the first colon separates module and callable;
/// optional extras are ignored.
pub(crate) fn console_script_entry(root: &Path, name: &str) -> Option<(String, String)> {
    let raw = std::fs::read_to_string(root.join("pyproject.toml")).ok()?;
    let mut in_scripts = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_scripts = trimmed.split('#').next().unwrap_or("").trim() == "[project.scripts]";
            continue;
        }
        if !in_scripts || trimmed.starts_with('#') {
            continue;
        }
        let (key, value) = trimmed.split_once('=')?;
        let key = key.trim().trim_matches(|ch| ch == '"' || ch == '\'');
        if key != name {
            continue;
        }
        let value = value
            .split('#')
            .next()
            .unwrap_or("")
            .trim()
            .trim_matches(|ch| ch == '"' || ch == '\'');
        let (module, function) = value.split_once(':')?;
        let module = module.trim();
        let function = function.trim().split('[').next()?.trim();
        if module.is_empty() || function.is_empty() {
            return None;
        }
        return Some((module.to_string(), function.to_string()));
    }
    None
}

pub(crate) fn append_guidance(
    prompt: &mut String,
    report: &VerificationReport,
    context: &RepairContext,
) {
    let Some(guidance) = repair_guidance(
        context.workspace_root.as_deref(),
        context.profile.as_deref(),
        context.overall_goal.as_deref(),
        &report.profile_failures,
    ) else {
        return;
    };
    prompt.push_str("\n\n");
    prompt.push_str(&guidance);
}

pub(crate) fn repair_guidance(
    root: Option<&Path>,
    profile: Option<&str>,
    goal: Option<&str>,
    profile_failures: &[String],
) -> Option<String> {
    if !profile_failures.iter().any(|reason| {
        reason == CLI_INVOCATION_MISSING
            || reason.starts_with(&format!("{CLI_INVOCATION_MISSING}:"))
    }) {
        return None;
    }
    let root = root?;
    let legacy_cli = profile.is_some_and(is_manifest_cli_profile);
    let locations = allowed_locations(root, profile, goal).ok()?;
    let programs = locations
        .into_iter()
        .map(|location| LaunchProgram::load(root, location))
        .collect::<Vec<_>>();
    Some(render_repair_guidance(&programs, legacy_cli))
}

fn render_repair_guidance(programs: &[LaunchProgram], legacy_cli: bool) -> String {
    let mut out = String::from(if legacy_cli {
        "README launch form: the README needs a usage example inside a section (## heading or deeper) that starts the resolved program. Accepted forms:\n"
    } else {
        "README launch form: the README needs a fenced usage example inside a section (## heading or deeper) that starts the resolved program. Accepted forms:\n"
    });
    for program in programs {
        let entrypoint = &program.location.entrypoint;
        if legacy_cli {
            out.push_str(&format!(
                "- python3 {entrypoint} --help  (resolved program {entrypoint})\n"
            ));
            continue;
        }
        let module = module_of(entrypoint);
        out.push_str(&format!(
            "- python3 {entrypoint} --help  (resolved program {entrypoint})\n\
- python3 -m {module} --help\n\
- PYTHONPATH=src python3 {entrypoint} --help\n\
- PYTHONPATH=src python3 -m {module} --help\n"
        ));
        for script in &program.console_scripts {
            out.push_str(&format!(
                "- {script} --help  (console script mapped to {module} in [project.scripts])\n"
            ));
        }
    }
    out.push_str(if legacy_cli {
        "Put the example in a section under a heading of level 2 or deeper. Fix README.md only; do not change the program location or package."
    } else {
        "Put the example in a closed fenced code block (or on a line starting with `$ `) under a heading of level 2 or deeper. Fix README.md only; do not change the program location or package."
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn location(entrypoint: &str) -> ProgramLocation {
        ProgramLocation {
            package: "app".to_string(),
            entrypoint: entrypoint.to_string(),
        }
    }

    #[test]
    fn attached_module_option_equals_spaced_form_and_package_form() {
        let main = location("src/app/main.py");
        for line in ["python3 -m app.main hello", "python3 -mapp.main hello"] {
            assert_eq!(
                classify_line(line, &main, &[]),
                Some(LaunchForm::Module),
                "{line}"
            );
        }
        for line in [
            "PYTHONPATH=src python3 -m app.main hello",
            "PYTHONPATH=src python3 -mapp.main hello",
        ] {
            assert_eq!(
                classify_line(line, &main, &[]),
                Some(LaunchForm::EnvModule),
                "{line}"
            );
        }
        assert_eq!(classify_line("python3 -module hello", &main, &[]), None);

        let package_main = location("src/app/__main__.py");
        for line in [
            "python3 -m app hello",
            "python3 -mapp hello",
            "python3 -m app.__main__ hello",
        ] {
            assert_eq!(
                classify_line(line, &package_main, &["app".to_string()]),
                Some(LaunchForm::Module),
                "{line}"
            );
        }
        assert_eq!(
            classify_line(
                "python3 -m other hello",
                &package_main,
                &["app".to_string()]
            ),
            None
        );
    }
}
