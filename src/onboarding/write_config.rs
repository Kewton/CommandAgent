//! Config writing and preset rendering for first-run setup (Issue #1359).
//!
//! `preset_toml` is shared with later onboarding work: it renders the exact
//! `default_preset` + `[preset.<name>]` text and validates every value so the
//! strict config parser accepts it. Writing creates only a new file; an
//! existing file's bytes are never changed, and a fragment for that file is
//! proposed instead.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::sensitive_data::MAX_DOTENV_BYTES;

use super::detect;

pub(crate) const DEFAULT_PRESET_NAME: &str = "default";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PresetProvider {
    Ollama,
    LmStudio,
    OpenAiCompatible,
    OpenAi,
    Gemini,
    Anthropic,
}

impl PresetProvider {
    pub(crate) const ALL: [Self; 6] = [
        Self::Ollama,
        Self::LmStudio,
        Self::OpenAiCompatible,
        Self::OpenAi,
        Self::Gemini,
        Self::Anthropic,
    ];

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Ollama => "ollama",
            Self::LmStudio => "lm-studio",
            Self::OpenAiCompatible => "openai-compatible",
            Self::OpenAi => "openai",
            Self::Gemini => "gemini",
            Self::Anthropic => "anthropic",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PresetDraft {
    pub(crate) provider: PresetProvider,
    pub(crate) base_url: Option<String>,
    pub(crate) model: String,
}

fn valid_preset_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

/// Render a complete `default_preset` + `[preset.<name>]` fragment. Returns
/// `None` when any value would not be accepted by the strict config parser.
pub(crate) fn preset_toml(name: &str, draft: &PresetDraft) -> Option<String> {
    preset_toml_with_ollama_host(name, draft, None)
}

/// Render the same fragment, adding `ollama_host` when an `ollama` preset was
/// detected on a non-default host. The default host emits no line.
pub(crate) fn preset_toml_with_ollama_host(
    name: &str,
    draft: &PresetDraft,
    ollama_host: Option<&str>,
) -> Option<String> {
    if !valid_preset_name(name) || !detect::model_id_writable(&draft.model) {
        return None;
    }
    let base_url = match draft.provider {
        PresetProvider::OpenAiCompatible => {
            let raw = draft.base_url.as_deref()?;
            Some(detect::validate_base_url(raw)?)
        }
        _ => {
            if draft.base_url.is_some() {
                return None;
            }
            None
        }
    };
    let ollama_host = match draft.provider {
        PresetProvider::Ollama => match ollama_host {
            Some(raw) => {
                let normalized = crate::config::ollama_host::normalize(raw).ok()?;
                (normalized != crate::config::ollama_host::DEFAULT_OLLAMA_HOST)
                    .then_some(normalized)
            }
            None => None,
        },
        _ => {
            if ollama_host.is_some() {
                return None;
            }
            None
        }
    };
    if draft.provider == PresetProvider::OpenAi {
        crate::openai_model::validate_strict_id(&draft.model, "executor").ok()?;
    }
    let mut text = String::new();
    text.push_str(&format!("default_preset = \"{name}\"\n\n"));
    text.push_str(&format!("[preset.{name}]\n"));
    text.push_str(&format!("provider = \"{}\"\n", draft.provider.as_str()));
    if let Some(ollama_host) = ollama_host {
        text.push_str(&format!("ollama_host = \"{ollama_host}\"\n"));
    }
    if let Some(base_url) = base_url {
        text.push_str(&format!("base_url = \"{base_url}\"\n"));
    }
    text.push_str(&format!("model = \"{}\"\n", draft.model));
    Some(text)
}

/// Render the explicit CommandInfer preset used by `--init`. The base URL is
/// an environment reference so the URL value and any credentials are never
/// written into the config file.
pub(crate) fn commandinfer_preset_toml(
    name: &str,
    model: &str,
    context_budget: Option<usize>,
) -> Option<String> {
    if !valid_preset_name(name) || !detect::model_id_writable(model) {
        return None;
    }
    if context_budget == Some(0) {
        return None;
    }
    let mut text = String::new();
    text.push_str(&format!("default_preset = \"{name}\"\n\n"));
    text.push_str(&format!("[preset.{name}]\n"));
    text.push_str("provider = \"commandinfer\"\n");
    text.push_str(&format!(
        "base_url = \"${{{}}}\"\n",
        crate::config::commandinfer::BASE_URL_ENV
    ));
    text.push_str(&format!("model = \"{model}\"\n"));
    if let Some(budget) = context_budget {
        text.push_str(&format!("context_budget = {budget}\n"));
    }
    Some(text)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConfigTargetState {
    Absent,
    Existing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ConfigOutcome {
    Written(PathBuf),
    Existing { path: PathBuf, fragment: String },
    Unsupported(PathBuf),
}

pub(crate) fn config_path(base: &Path) -> PathBuf {
    base.join(".commandagent").join("config.toml")
}

#[cfg(unix)]
pub(crate) fn config_state(base: &Path) -> Result<ConfigTargetState, anyhow::Error> {
    use std::os::fd::AsRawFd;

    let base_fd = super::secure_fs::open_base(base)?;
    let Some(dir) = super::secure_fs::open_existing_commandagent_dir(base, base_fd.as_raw_fd())?
    else {
        return Ok(ConfigTargetState::Absent);
    };
    let path = config_path(base);
    let name = c"config.toml";
    if super::secure_fs::open_existing(dir.as_raw_fd(), name, &path, false)?.is_some() {
        Ok(ConfigTargetState::Existing)
    } else {
        Ok(ConfigTargetState::Absent)
    }
}

#[cfg(not(unix))]
pub(crate) fn config_state(base: &Path) -> Result<ConfigTargetState, anyhow::Error> {
    if config_path(base).exists() {
        Ok(ConfigTargetState::Existing)
    } else {
        Ok(ConfigTargetState::Absent)
    }
}

fn existing_preset_names(text: &str) -> BTreeSet<String> {
    if let Ok(table) = text.parse::<toml::Table>() {
        let mut names = BTreeSet::new();
        if let Some(presets) = table.get("preset").and_then(toml::Value::as_table) {
            names.extend(presets.keys().cloned());
        }
        return names;
    }
    let mut names = BTreeSet::new();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        let Some(inner) = line
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
        else {
            continue;
        };
        let Some(rest) = inner.trim().strip_prefix("preset.") else {
            continue;
        };
        let rest = rest.trim();
        let name = rest
            .strip_prefix('"')
            .and_then(|rest| rest.strip_suffix('"'))
            .or_else(|| {
                rest.strip_prefix('\'')
                    .and_then(|rest| rest.strip_suffix('\''))
            })
            .unwrap_or(rest);
        if !name.is_empty() {
            names.insert(name.to_string());
        }
    }
    names
}

fn choose_free_name(existing: &BTreeSet<String>) -> String {
    if !existing.contains(DEFAULT_PRESET_NAME) {
        return DEFAULT_PRESET_NAME.to_string();
    }
    for suffix in 2..=9999_u32 {
        let candidate = format!("default-{suffix}");
        if !existing.contains(&candidate) {
            return candidate;
        }
    }
    "default-2".to_string()
}

#[cfg(unix)]
fn existing_outcome_with(
    existing_fd: &std::os::fd::OwnedFd,
    path: &Path,
    render: &dyn Fn(&str) -> Option<String>,
) -> anyhow::Result<ConfigOutcome> {
    let bytes = super::secure_fs::read_bounded(existing_fd, path)?;
    let name = if bytes.len() > MAX_DOTENV_BYTES {
        "default-2".to_string()
    } else {
        match std::str::from_utf8(&bytes) {
            Ok(text) => choose_free_name(&existing_preset_names(text)),
            Err(_) => DEFAULT_PRESET_NAME.to_string(),
        }
    };
    let fragment = render(&name).ok_or_else(|| {
        anyhow::anyhow!("{}: could not build the preset fragment", path.display())
    })?;
    Ok(ConfigOutcome::Existing {
        path: path.to_path_buf(),
        fragment,
    })
}

#[cfg(unix)]
fn existing_outcome(
    existing_fd: &std::os::fd::OwnedFd,
    path: &Path,
    draft: &PresetDraft,
    ollama_host: Option<&str>,
) -> anyhow::Result<ConfigOutcome> {
    existing_outcome_with(existing_fd, path, &|name| {
        preset_toml_with_ollama_host(name, draft, ollama_host)
    })
}

#[cfg(unix)]
pub(crate) fn write_config(
    base: &Path,
    draft: &PresetDraft,
    ops: &super::secure_fs::CreateOps,
) -> anyhow::Result<ConfigOutcome> {
    write_config_with_ollama_host(base, draft, None, ops)
}

#[cfg(unix)]
pub(crate) fn write_config_with_ollama_host(
    base: &Path,
    draft: &PresetDraft,
    ollama_host: Option<&str>,
    ops: &super::secure_fs::CreateOps,
) -> anyhow::Result<ConfigOutcome> {
    use std::os::fd::AsRawFd;

    let base_fd = super::secure_fs::open_base(base)?;
    let (dir, _) = super::secure_fs::open_or_create_commandagent_dir(base, base_fd.as_raw_fd())?;
    let path = config_path(base);
    let name = c"config.toml";
    if let Some(existing) = super::secure_fs::open_existing(dir.as_raw_fd(), name, &path, false)? {
        return existing_outcome(&existing, &path, draft, ollama_host);
    }
    let fragment = preset_toml_with_ollama_host(DEFAULT_PRESET_NAME, draft, ollama_host)
        .ok_or_else(|| {
            anyhow::anyhow!("{}: could not build the preset fragment", path.display())
        })?;
    match super::secure_fs::create_new_file(dir.as_raw_fd(), name, &path, fragment.as_bytes(), ops)?
    {
        super::secure_fs::CreateOutcome::Created => Ok(ConfigOutcome::Written(path)),
        super::secure_fs::CreateOutcome::AlreadyExists => {
            let existing = super::secure_fs::open_existing(dir.as_raw_fd(), name, &path, false)?
                .ok_or_else(|| {
                    anyhow::anyhow!("{}: could not create the file atomically", path.display())
                })?;
            existing_outcome(&existing, &path, draft, ollama_host)
        }
        super::secure_fs::CreateOutcome::Unsupported => Ok(ConfigOutcome::Unsupported(path)),
    }
}

#[cfg(unix)]
pub(crate) fn write_commandinfer_config(
    base: &Path,
    model: &str,
    context_budget: Option<usize>,
    ops: &super::secure_fs::CreateOps,
) -> anyhow::Result<ConfigOutcome> {
    use std::os::fd::AsRawFd;

    let base_fd = super::secure_fs::open_base(base)?;
    let (dir, _) = super::secure_fs::open_or_create_commandagent_dir(base, base_fd.as_raw_fd())?;
    let path = config_path(base);
    let name = c"config.toml";
    let render = |preset_name: &str| commandinfer_preset_toml(preset_name, model, context_budget);
    if let Some(existing) = super::secure_fs::open_existing(dir.as_raw_fd(), name, &path, false)? {
        return existing_outcome_with(&existing, &path, &render);
    }
    let fragment = render(DEFAULT_PRESET_NAME).ok_or_else(|| {
        anyhow::anyhow!("{}: could not build the preset fragment", path.display())
    })?;
    match super::secure_fs::create_new_file(dir.as_raw_fd(), name, &path, fragment.as_bytes(), ops)?
    {
        super::secure_fs::CreateOutcome::Created => Ok(ConfigOutcome::Written(path)),
        super::secure_fs::CreateOutcome::AlreadyExists => {
            let existing = super::secure_fs::open_existing(dir.as_raw_fd(), name, &path, false)?
                .ok_or_else(|| {
                    anyhow::anyhow!("{}: could not create the file atomically", path.display())
                })?;
            existing_outcome_with(&existing, &path, &render)
        }
        super::secure_fs::CreateOutcome::Unsupported => Ok(ConfigOutcome::Unsupported(path)),
    }
}

#[cfg(not(unix))]
pub(crate) fn write_commandinfer_config(
    base: &Path,
    model: &str,
    context_budget: Option<usize>,
    _ops: &(),
) -> anyhow::Result<ConfigOutcome> {
    let path = config_path(base);
    let _fragment = commandinfer_preset_toml(DEFAULT_PRESET_NAME, model, context_budget)
        .ok_or_else(|| {
            anyhow::anyhow!("{}: could not build the preset fragment", path.display())
        })?;
    Ok(ConfigOutcome::Unsupported(path))
}

#[cfg(not(unix))]
pub(crate) fn write_config(
    base: &Path,
    draft: &PresetDraft,
    ops: &(),
) -> anyhow::Result<ConfigOutcome> {
    write_config_with_ollama_host(base, draft, None, ops)
}

#[cfg(not(unix))]
pub(crate) fn write_config_with_ollama_host(
    base: &Path,
    draft: &PresetDraft,
    ollama_host: Option<&str>,
    _ops: &(),
) -> anyhow::Result<ConfigOutcome> {
    let path = config_path(base);
    let _fragment = preset_toml_with_ollama_host(DEFAULT_PRESET_NAME, draft, ollama_host)
        .ok_or_else(|| {
            anyhow::anyhow!("{}: could not build the preset fragment", path.display())
        })?;
    Ok(ConfigOutcome::Unsupported(path))
}
