//! Safe `--save` target resolution and next-start validation for `/model` and
//! `/provider` (Issue #1366).
//!
//! The guiding rule is that no save path may delete the user's file. Ambiguous
//! or unsafe inputs are refused with a reason and the manual fragment instead.

use std::path::{Path, PathBuf};

use super::{Config, OpenAiCompatibleConfig, ProviderCliOptions, ProviderRole};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SettingKey {
    Model,
    Provider,
}

impl SettingKey {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Provider => "provider",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SaveRefusal {
    pub(crate) message: String,
    pub(crate) wrote: bool,
}

impl SaveRefusal {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            wrote: false,
        }
    }

    fn after_write(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            wrote: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SaveOutcome {
    Saved { path: PathBuf, notes: Vec<String> },
    Refused(SaveRefusal),
}

impl OpenAiCompatibleConfig {
    pub(crate) fn release_role(&mut self, role: ProviderRole) {
        match role {
            ProviderRole::Executor => self.executor = false,
            ProviderRole::Planner => self.planner = false,
            ProviderRole::Classifier => self.classifier = false,
        }
    }

    pub(crate) fn any_role(&self) -> bool {
        self.executor || self.planner || self.classifier
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LayerKind {
    WorkspaceCommandagent,
    WorkspaceAnvil,
    HomeCommandagent,
    HomeAnvil,
}

impl LayerKind {
    fn is_anvil(self) -> bool {
        matches!(self, Self::WorkspaceAnvil | Self::HomeAnvil)
    }

    fn is_home(self) -> bool {
        matches!(self, Self::HomeCommandagent | Self::HomeAnvil)
    }

    fn dir_name(self) -> &'static str {
        match self {
            Self::WorkspaceCommandagent | Self::HomeCommandagent => ".commandagent",
            Self::WorkspaceAnvil | Self::HomeAnvil => ".anvil",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Layer {
    pub(crate) path: PathBuf,
    pub(crate) kind: LayerKind,
    pub(crate) bytes: Vec<u8>,
}

fn normalize_home(home: Option<&Path>) -> Option<&Path> {
    home.filter(|path| !path.as_os_str().is_empty() && path.is_absolute())
}

fn layer_kinds() -> [LayerKind; 4] {
    [
        LayerKind::WorkspaceCommandagent,
        LayerKind::WorkspaceAnvil,
        LayerKind::HomeCommandagent,
        LayerKind::HomeAnvil,
    ]
}

fn has_env_reference(bytes: &[u8]) -> bool {
    bytes.windows(2).any(|window| window == b"${")
}

fn layer_defines_preset(bytes: &[u8], name: &str) -> bool {
    let text = String::from_utf8_lossy(bytes);
    text.lines().any(|raw_line| {
        let line = super::strip_toml_comment(raw_line).trim();
        let Some(inner) = line
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
        else {
            return false;
        };
        if inner.starts_with('[') {
            return false;
        }
        inner
            .trim()
            .strip_prefix("preset.")
            .is_some_and(|preset| preset.trim() == name)
    })
}

fn safe_snippet(preset: &str, key: SettingKey, value: &str) -> Option<String> {
    let valid = match key {
        SettingKey::Model => crate::onboarding::detect::model_id_writable(value),
        SettingKey::Provider => {
            value == "ollama"
                || value == "lm-studio"
                || value == "openai"
                || value == "gemini"
                || value == "anthropic"
        }
    };
    valid.then(|| format!("[preset.{preset}]\n{} = \"{value}\"\n", key.as_str()))
}

fn with_snippet(
    reason: &str,
    owner_path: &Path,
    preset: &str,
    key: SettingKey,
    value: &str,
) -> String {
    match safe_snippet(preset, key, value) {
        Some(snippet) => format!(
            "{reason}\nTo apply it manually, add this to {}:\n{snippet}",
            owner_path.display()
        ),
        None => reason.to_string(),
    }
}

#[cfg(unix)]
struct OwnerSubstitute<'a> {
    kind: LayerKind,
    path: &'a Path,
    bytes: &'a [u8],
}

#[cfg(unix)]
fn read_layers(workspace_root: &Path, home: Option<&Path>) -> Result<Vec<Layer>, SaveRefusal> {
    read_layers_with_substitute(workspace_root, home, None)
}

#[cfg(unix)]
fn read_layers_with_substitute(
    workspace_root: &Path,
    home: Option<&Path>,
    substitute: Option<OwnerSubstitute<'_>>,
) -> Result<Vec<Layer>, SaveRefusal> {
    use std::os::fd::AsRawFd;

    use crate::onboarding::secure_fs;

    let home = normalize_home(home);
    let paths = super::default_preset::config_paths_with_home(workspace_root, home);
    let kinds = layer_kinds();
    let mut layers = Vec::new();
    for (index, path) in paths.into_iter().enumerate() {
        let kind = kinds[index];
        let base_root = if kind.is_home() {
            match home {
                Some(home) => home,
                None => continue,
            }
        } else {
            workspace_root
        };
        if let Some(substitute) = substitute.as_ref()
            && substitute.kind == kind
            && substitute.path == path
        {
            layers.push(Layer {
                path,
                kind,
                bytes: substitute.bytes.to_vec(),
            });
            continue;
        }
        let dir_path = base_root.join(kind.dir_name());
        let dir_name = std::ffi::CString::new(kind.dir_name())
            .map_err(|_| SaveRefusal::new("directory name contains a NUL byte"))?;
        let base_fd =
            secure_fs::open_base(base_root).map_err(|error| SaveRefusal::new(error.to_string()))?;
        let Some(dir) =
            secure_fs::open_existing_named_dir(base_fd.as_raw_fd(), &dir_name, &dir_path)
                .map_err(|error| SaveRefusal::new(error.to_string()))?
        else {
            continue;
        };
        let name = c"config.toml";
        let Some(snapshot) = secure_fs::read_existing_regular(dir.as_raw_fd(), name, &path)
            .map_err(|error| SaveRefusal::new(error.to_string()))?
        else {
            continue;
        };
        layers.push(Layer {
            path,
            kind,
            bytes: snapshot.bytes,
        });
    }
    Ok(layers)
}

fn top_level_default_preset_from_bytes(
    path: &Path,
    bytes: &[u8],
) -> Result<Option<String>, SaveRefusal> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| SaveRefusal::new(format!("{}: is not valid UTF-8", path.display())))?;
    if let Err(error) = text.parse::<toml::Table>() {
        return Err(SaveRefusal::new(super::validation::invalid_toml_location(
            path, text, &error,
        )));
    }
    for (index, raw_line) in text.lines().enumerate() {
        let line_no = index + 1;
        if let Err(error) = super::toml_comment::reject_uninterpretable(path, line_no, raw_line) {
            return Err(SaveRefusal::new(format!("{error:#}")));
        }
        let line = super::strip_toml_comment(raw_line).trim();
        if line.starts_with('[') {
            break;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim() != "default_preset" {
            continue;
        }
        let name = super::default_preset::parse_default_preset_value(
            path,
            line_no,
            "default_preset",
            value.trim(),
        )
        .map_err(|error| SaveRefusal::new(format!("{error:#}")))?;
        return Ok(Some(name));
    }
    Ok(None)
}

fn effective_preset_name(
    layers: &[Layer],
    cli_preset: Option<&str>,
    no_preset: bool,
) -> Result<Option<String>, SaveRefusal> {
    if no_preset {
        return Ok(None);
    }
    if let Some(name) = cli_preset {
        let name = name.trim();
        return Ok((!name.is_empty()).then_some(name.to_string()));
    }
    for layer in layers {
        if let Some(name) = top_level_default_preset_from_bytes(&layer.path, &layer.bytes)? {
            return Ok(Some(name));
        }
    }
    Ok(None)
}

fn find_owner(layers: &[Layer], name: &str) -> Option<usize> {
    layers
        .iter()
        .position(|layer| layer_defines_preset(&layer.bytes, name))
}

fn resolve_named_preset_from_layers(
    layers: &[(PathBuf, super::ConfigFile)],
    name: &str,
    chain: &mut Vec<String>,
) -> Result<super::PresetConfig, SaveRefusal> {
    if let Some(start) = chain.iter().position(|entry| entry == name) {
        let mut cycle = chain[start..].to_vec();
        cycle.push(name.to_string());
        return Err(SaveRefusal::new(format!(
            "preset inheritance cycle: {}",
            cycle.join(" -> ")
        )));
    }
    chain.push(name.to_string());
    let mut found = false;
    let mut merged = super::PresetConfig::default();
    for (_, file) in layers {
        let Some(preset) = file.presets.get(name) else {
            continue;
        };
        found = true;
        super::resolution::merge_preset(&mut merged, preset);
        if super::resolution::preset_missing_keys(&merged).is_empty() {
            break;
        }
    }
    if !found {
        let paths = layers
            .iter()
            .map(|(path, _)| path.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        chain.pop();
        return Err(SaveRefusal::new(format!(
            "preset '{name}' not found in {paths} (key: preset.{name})"
        )));
    }
    if let Some(parent) = merged.extends.as_ref().map(|value| value.value.clone()) {
        let inherited =
            resolve_named_preset_from_layers(layers, &parent, chain).map_err(|mut error| {
                error.message = format!("preset '{name}' extends '{parent}': {}", error.message);
                error
            })?;
        super::resolution::merge_inherited_preset(&mut merged, &inherited);
    }
    chain.pop();
    Ok(merged)
}

fn validate_next_start(
    layers: &[Layer],
    owner_index: usize,
    new_bytes: &[u8],
    preset_name: &str,
) -> Result<(), SaveRefusal> {
    use clap::Parser;

    let mut parsed = Vec::new();
    for (index, layer) in layers.iter().enumerate() {
        let bytes = if index == owner_index {
            new_bytes
        } else {
            &layer.bytes
        };
        if has_env_reference(bytes) {
            return Err(SaveRefusal::new(format!(
                "{}: contains an environment reference (`${{...}}`)",
                layer.path.display()
            )));
        }
        let text = std::str::from_utf8(bytes).map_err(|_| {
            SaveRefusal::new(format!("{}: is not valid UTF-8", layer.path.display()))
        })?;
        let file = super::parse_config_file(&layer.path, text, Some(preset_name))
            .map_err(|error| SaveRefusal::new(format!("{error:#}")))?;
        parsed.push((layer.path.clone(), file));
    }
    let preset = resolve_named_preset_from_layers(&parsed, preset_name, &mut Vec::new())?;
    let cli = crate::cli::Cli::try_parse_from(["commandagent"])
        .map_err(|error| SaveRefusal::new(format!("{error:#}")))?;
    let resolved = super::resolution::resolve_providers(
        &cli,
        &Some(preset.clone()),
        &ProviderCliOptions::default(),
    )
    .map_err(|error| SaveRefusal::new(format!("{error:#}")))?;
    super::compatible_reasoning_replay::resolve(
        &Some(preset),
        resolved.openai_compatible.is_some(),
    )
    .map_err(|error| SaveRefusal::new(format!("{error:#}")))?;
    Ok(())
}

#[cfg(unix)]
fn draft_from_config(
    config: &Config,
) -> Result<crate::onboarding::write_config::PresetDraft, SaveRefusal> {
    use crate::onboarding::write_config::{PresetDraft, PresetProvider};

    let (provider, base_url) = if config
        .openai_compatible
        .as_ref()
        .is_some_and(|compatible| compatible.applies_to(ProviderRole::Executor))
    {
        let compatible = config
            .openai_compatible
            .as_ref()
            .expect("checked openai-compatible executor role");
        (
            PresetProvider::OpenAiCompatible,
            Some(compatible.base_url.clone()),
        )
    } else {
        let provider = match config.provider {
            super::Provider::Ollama => PresetProvider::Ollama,
            super::Provider::LmStudio => PresetProvider::LmStudio,
            super::Provider::Openai => PresetProvider::OpenAi,
            super::Provider::Gemini => PresetProvider::Gemini,
            super::Provider::Anthropic => PresetProvider::Anthropic,
        };
        (provider, None)
    };
    let draft = PresetDraft {
        provider,
        base_url,
        model: config.model.clone(),
    };
    if crate::onboarding::write_config::preset_toml(
        crate::onboarding::write_config::DEFAULT_PRESET_NAME,
        &draft,
    )
    .is_none()
    {
        return Err(SaveRefusal::new(
            "could not build a valid [preset.default] fragment from the current session",
        ));
    }
    Ok(draft)
}

#[cfg(unix)]
fn save_setting_unix(
    workspace_root: &Path,
    home: Option<&Path>,
    cli_preset: Option<&str>,
    no_preset: bool,
    config: &Config,
    key: SettingKey,
    value: &str,
) -> SaveOutcome {
    use crate::onboarding::secure_fs;

    save_setting_unix_with(
        workspace_root,
        home,
        cli_preset,
        no_preset,
        config,
        key,
        value,
        &secure_fs::ReplaceOps::default(),
        &secure_fs::CreateOps::default(),
    )
}

#[cfg(unix)]
#[allow(
    clippy::too_many_arguments,
    reason = "forwards the save arguments plus the injectable replace and create operations"
)]
fn save_setting_unix_with(
    workspace_root: &Path,
    home: Option<&Path>,
    cli_preset: Option<&str>,
    no_preset: bool,
    config: &Config,
    key: SettingKey,
    value: &str,
    replace_ops: &crate::onboarding::secure_fs::ReplaceOps<'_>,
    create_ops: &crate::onboarding::secure_fs::CreateOps,
) -> SaveOutcome {
    use std::os::fd::AsRawFd;

    use crate::onboarding::{secure_fs, write_config};

    let home = normalize_home(home);
    let layers = match read_layers(workspace_root, home) {
        Ok(layers) => layers,
        Err(refusal) => return SaveOutcome::Refused(refusal),
    };
    let preset_name = match effective_preset_name(&layers, cli_preset, no_preset) {
        Ok(name) => name,
        Err(refusal) => return SaveOutcome::Refused(refusal),
    };
    let check_default_preset = cli_preset.map(str::trim).unwrap_or("").is_empty();
    let Some(preset_name) = preset_name else {
        if no_preset {
            return SaveOutcome::Refused(SaveRefusal::new(
                "nothing was saved: this session started with --no-preset. Start without --no-preset or run `commandagent --init` to save a preset.",
            ));
        }
        let home_config_exists = layers
            .iter()
            .any(|layer| layer.kind == LayerKind::HomeCommandagent);
        if home_config_exists {
            let path = home.map(|home| home.join(".commandagent").join("config.toml"));
            let path_text = path
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "~/.commandagent/config.toml".to_string());
            return SaveOutcome::Refused(SaveRefusal::new(format!(
                "nothing was saved: no preset is active and {path_text} already exists. Run `commandagent --init` or start with `--preset <name>`."
            )));
        }
        let Some(home) = home else {
            return SaveOutcome::Refused(SaveRefusal::new(
                "nothing was saved: HOME is not set and no preset is active, so only a workspace config could be updated.",
            ));
        };
        let draft = match draft_from_config(config) {
            Ok(draft) => draft,
            Err(refusal) => return SaveOutcome::Refused(refusal),
        };
        let outcome = write_config::write_config(home, &draft, create_ops);
        return match outcome {
            Ok(write_config::ConfigOutcome::Written(path)) => {
                let mut notes = Vec::new();
                if layers.iter().any(|layer| {
                    layer.kind == LayerKind::WorkspaceCommandagent
                        && layer_defines_preset(&layer.bytes, write_config::DEFAULT_PRESET_NAME)
                }) {
                    let workspace_path = workspace_root.join(".commandagent").join("config.toml");
                    notes.push(format!(
                        "warning: {} also defines [preset.default], which takes precedence over the new {} on the next start",
                        workspace_path.display(),
                        path.display()
                    ));
                }
                SaveOutcome::Saved { path, notes }
            }
            Ok(write_config::ConfigOutcome::Existing { path, fragment }) => {
                SaveOutcome::Refused(SaveRefusal::new(format!(
                    "nothing was saved: {} already exists. Run `commandagent --init` or start with `--preset <name>`. Add this fragment manually:\n{fragment}",
                    path.display()
                )))
            }
            Ok(write_config::ConfigOutcome::Unsupported(path)) => {
                let snippet = write_config::preset_toml(write_config::DEFAULT_PRESET_NAME, &draft)
                    .unwrap_or_default();
                SaveOutcome::Refused(SaveRefusal::new(format!(
                    "nothing was saved: {} cannot be written atomically on this platform. Add this fragment manually:\n{snippet}",
                    path.display()
                )))
            }
            Err(error) => {
                SaveOutcome::Refused(SaveRefusal::new(format!("nothing was saved: {error:#}")))
            }
        };
    };
    let Some(owner_index) = find_owner(&layers, &preset_name) else {
        let reason = format!(
            "nothing was saved: preset '{preset_name}' is not defined by an explicit [preset.{preset_name}] table in any config file"
        );
        let owner_path = home
            .map(|home| home.join(".commandagent").join("config.toml"))
            .unwrap_or_else(|| workspace_root.join(".commandagent").join("config.toml"));
        return SaveOutcome::Refused(SaveRefusal::new(with_snippet(
            &reason,
            &owner_path,
            &preset_name,
            key,
            value,
        )));
    };
    let owner = &layers[owner_index];
    if owner.kind.is_anvil() {
        let reason = format!(
            "nothing was saved: preset '{preset_name}' is defined in {} (.anvil); refusing to rewrite it automatically",
            owner.path.display()
        );
        return SaveOutcome::Refused(SaveRefusal::new(with_snippet(
            &reason,
            &owner.path,
            &preset_name,
            key,
            value,
        )));
    }
    if let Some(offender) = layers.iter().find(|layer| has_env_reference(&layer.bytes)) {
        let reason = if offender.path == owner.path {
            format!(
                "nothing was saved: {} contains an environment reference (`${{...}}`); refusing to rewrite it automatically",
                offender.path.display()
            )
        } else {
            format!(
                "nothing was saved: {} contains an environment reference (`${{...}}`); refusing to rewrite {} automatically",
                offender.path.display(),
                owner.path.display()
            )
        };
        return SaveOutcome::Refused(SaveRefusal::new(with_snippet(
            &reason,
            &owner.path,
            &preset_name,
            key,
            value,
        )));
    }
    if !secure_fs::ATOMIC_SWAP_SUPPORTED {
        return SaveOutcome::Refused(SaveRefusal::new(with_snippet(
            "nothing was saved: this platform cannot swap the config file atomically",
            &owner.path,
            &preset_name,
            key,
            value,
        )));
    }
    let base_root = if owner.kind.is_home() {
        match home {
            Some(home) => home,
            None => {
                return SaveOutcome::Refused(SaveRefusal::new(
                    "nothing was saved: HOME is required to write the home config file",
                ));
            }
        }
    } else {
        workspace_root
    };
    let dir_path = base_root.join(owner.kind.dir_name());
    let dir_name = match std::ffi::CString::new(owner.kind.dir_name()) {
        Ok(name) => name,
        Err(_) => {
            return SaveOutcome::Refused(SaveRefusal::new(
                "nothing was saved: directory name contains a NUL byte",
            ));
        }
    };
    let base_fd = match secure_fs::open_base(base_root) {
        Ok(fd) => fd,
        Err(error) => return SaveOutcome::Refused(SaveRefusal::new(error.to_string())),
    };
    let dir = match secure_fs::open_existing_named_dir(base_fd.as_raw_fd(), &dir_name, &dir_path) {
        Ok(Some(dir)) => dir,
        Ok(None) => {
            return SaveOutcome::Refused(SaveRefusal::new(format!(
                "nothing was saved: {} is not available",
                dir_path.display()
            )));
        }
        Err(error) => return SaveOutcome::Refused(SaveRefusal::new(error.to_string())),
    };
    let owner_path = owner.path.clone();
    let owner_kind = owner.kind;
    let workspace_owned = workspace_root.to_path_buf();
    let home_owned = home.map(Path::to_path_buf);
    let preset_owned = preset_name.clone();
    let value_owned = value.to_string();
    let owner_path_for_build = owner_path.clone();
    let build_new =
        move |snapshot: &secure_fs::Snapshot| -> Result<secure_fs::Build, secure_fs::Refusal> {
            let substitute = OwnerSubstitute {
                kind: owner_kind,
                path: &owner_path_for_build,
                bytes: &snapshot.bytes,
            };
            let fresh_layers = read_layers_with_substitute(
                &workspace_owned,
                home_owned.as_deref(),
                Some(substitute),
            )
            .map_err(|refusal| secure_fs::Refusal::plain(refusal.message))?;
            if let Some(offender) = fresh_layers
                .iter()
                .find(|layer| has_env_reference(&layer.bytes))
            {
                let reason = if offender.path == owner_path_for_build {
                    format!(
                        "{} contains an environment reference (`${{...}}`); refusing to rewrite it automatically",
                        offender.path.display()
                    )
                } else {
                    format!(
                        "{} contains an environment reference (`${{...}}`); refusing to rewrite {} automatically",
                        offender.path.display(),
                        owner_path_for_build.display()
                    )
                };
                return Err(secure_fs::Refusal::plain(reason));
            }
            let Some(fresh_owner_index) = fresh_layers
                .iter()
                .position(|layer| layer.kind == owner_kind && layer.path == owner_path_for_build)
            else {
                return Ok(secure_fs::Build::Changed);
            };
            if find_owner(&fresh_layers, &preset_owned) != Some(fresh_owner_index)
                || fresh_layers[fresh_owner_index].kind.is_anvil()
            {
                return Ok(secure_fs::Build::Changed);
            }
            if check_default_preset
                && !matches!(
                    effective_preset_name(&fresh_layers, None, false),
                    Ok(Some(name)) if name == preset_owned
                )
            {
                return Ok(secure_fs::Build::Changed);
            }
            let new_bytes = crate::onboarding::edit_config::edit_preset_setting(
                &owner_path_for_build,
                &snapshot.bytes,
                &preset_owned,
                key.as_str(),
                &value_owned,
            )
            .map_err(|error| secure_fs::Refusal::plain(format!("{error:#}")))?;
            validate_next_start(&fresh_layers, fresh_owner_index, &new_bytes, &preset_owned)
                .map_err(|refusal| {
                    secure_fs::Refusal::plain(format!(
                        "the saved settings would make the next start fail: {}",
                        refusal.message
                    ))
                })?;
            Ok(secure_fs::Build::Write(new_bytes))
        };
    let outcome = secure_fs::replace_existing_file(
        dir.as_raw_fd(),
        c"config.toml",
        &owner_path,
        build_new,
        replace_ops,
    );
    match outcome {
        Ok(secure_fs::ReplaceOutcome::Replaced { tightened }) => {
            let mut notes = Vec::new();
            if tightened {
                notes.push(
                    "the previous file was readable by group or others; the saved file is mode 0600"
                        .to_string(),
                );
            }
            SaveOutcome::Saved {
                path: owner_path,
                notes,
            }
        }
        Ok(secure_fs::ReplaceOutcome::Changed) => SaveOutcome::Refused(SaveRefusal::new(
            "nothing was saved: the config file changed while saving",
        )),
        Ok(secure_fs::ReplaceOutcome::Unsupported) => {
            SaveOutcome::Refused(SaveRefusal::new(with_snippet(
                "nothing was saved: this platform cannot swap the config file atomically",
                &owner_path,
                &preset_name,
                key,
                value,
            )))
        }
        Err(refusal) => {
            let wrote = refusal.wrote();
            let mut reason = refusal.to_string();
            if wrote {
                reason.push_str(" (the save was not fully rolled back; see the path above)");
            }
            if let Some(retained) = refusal.retained()
                && !reason.contains(&retained.display().to_string())
            {
                reason.push_str(&format!(" (retained path: {})", retained.display()));
            }
            let message = with_snippet(&reason, &owner_path, &preset_name, key, value);
            SaveOutcome::Refused(if wrote {
                SaveRefusal::after_write(message)
            } else {
                SaveRefusal::new(message)
            })
        }
    }
}

#[cfg(not(unix))]
fn save_setting_non_unix(
    workspace_root: &Path,
    home: Option<&Path>,
    cli_preset: Option<&str>,
    no_preset: bool,
    config: &Config,
    key: SettingKey,
    value: &str,
) -> SaveOutcome {
    use crate::onboarding::write_config;

    if no_preset {
        return SaveOutcome::Refused(SaveRefusal::new(
            "nothing was saved: this session started with --no-preset",
        ));
    }
    let preset = cli_preset
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .or_else(|| {
            super::default_preset::resolve_effective_preset_name_with_home(
                workspace_root,
                None,
                false,
                home,
            )
            .ok()
            .flatten()
        });
    match preset {
        Some(preset) => {
            let owner_path = workspace_root.join(".commandagent").join("config.toml");
            SaveOutcome::Refused(SaveRefusal::new(with_snippet(
                "nothing was saved: this platform cannot swap the config file atomically",
                &owner_path,
                &preset,
                key,
                value,
            )))
        }
        None => {
            let fragment = write_config::preset_toml(
                write_config::DEFAULT_PRESET_NAME,
                &write_config::PresetDraft {
                    provider: match config.provider {
                        super::Provider::Ollama => write_config::PresetProvider::Ollama,
                        super::Provider::LmStudio => write_config::PresetProvider::LmStudio,
                        super::Provider::Openai => write_config::PresetProvider::OpenAi,
                        super::Provider::Gemini => write_config::PresetProvider::Gemini,
                        super::Provider::Anthropic => write_config::PresetProvider::Anthropic,
                    },
                    base_url: None,
                    model: config.model.clone(),
                },
            )
            .unwrap_or_default();
            SaveOutcome::Refused(SaveRefusal::new(format!(
                "nothing was saved: this platform cannot write config files atomically. Add this fragment manually:\n{fragment}"
            )))
        }
    }
}

pub(crate) fn save_setting(
    workspace_root: &Path,
    home: Option<&Path>,
    cli_preset: Option<&str>,
    no_preset: bool,
    config: &Config,
    key: SettingKey,
    value: &str,
) -> SaveOutcome {
    #[cfg(unix)]
    {
        save_setting_unix(
            workspace_root,
            home,
            cli_preset,
            no_preset,
            config,
            key,
            value,
        )
    }
    #[cfg(not(unix))]
    {
        save_setting_non_unix(
            workspace_root,
            home,
            cli_preset,
            no_preset,
            config,
            key,
            value,
        )
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::ffi::CStr;
    use std::os::fd::RawFd;
    use std::os::unix::fs::DirBuilderExt;

    use clap::Parser;

    use super::*;
    use crate::cli::Cli;
    use crate::onboarding::secure_fs;

    fn make_fifo(path: &Path) {
        let name = std::ffi::CString::new(std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()))
            .unwrap();
        // SAFETY: `name` is a NUL-terminated path and mkfifo takes no other pointers.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    }

    fn conflicting_rename(dir_fd: RawFd, _from: &CStr, to: &CStr) -> std::io::Result<()> {
        // SAFETY: `dir_fd` is open and `to` is a valid NUL-terminated path.
        let fd = unsafe {
            libc::openat(
                dir_fd,
                to.as_ptr(),
                libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY,
                libc::c_uint::from(0o600_u16),
            )
        };
        if fd >= 0 {
            let body = b"existing by someone else";
            // SAFETY: `fd` is open for writing and `body` is readable for its length.
            let _ = unsafe { libc::write(fd, body.as_ptr().cast(), body.len()) };
            // SAFETY: `fd` was just opened here and is owned once.
            unsafe { libc::close(fd) };
        }
        Err(std::io::Error::from_raw_os_error(libc::EEXIST))
    }

    fn chmod_path(path: &Path, mode: libc::mode_t) {
        let name = std::ffi::CString::new(std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()))
            .unwrap();
        // SAFETY: `name` is a NUL-terminated path and `chmod` takes no other pointers.
        let result = unsafe { libc::chmod(name.as_ptr(), mode) };
        assert_eq!(result, 0, "chmod {} failed", path.display());
    }

    fn mode_of(path: &Path) -> libc::mode_t {
        let name = std::ffi::CString::new(std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()))
            .unwrap();
        // SAFETY: an all-zero `stat` is a valid plain-data value.
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `name` is NUL-terminated and `stat` is writable.
        assert_eq!(unsafe { libc::stat(name.as_ptr(), &raw mut stat) }, 0);
        stat.st_mode & 0o777
    }

    fn write_layer_in(base: &Path, dir_name: &str, body: &str, mode: libc::mode_t) -> PathBuf {
        let dir = base.join(dir_name);
        if !dir.exists() {
            std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        }
        let path = dir.join("config.toml");
        std::fs::write(&path, body).unwrap();
        chmod_path(&path, mode);
        path
    }

    fn write_layer(base: &Path, body: &str) -> PathBuf {
        write_layer_in(base, ".commandagent", body, 0o600)
    }

    fn session(workspace: &Path, provider: &str, model: &str) -> Config {
        Config::from_cli(
            Cli::parse_from([
                "commandagent",
                "--cwd",
                workspace.to_str().unwrap(),
                "--no-preset",
                "--provider",
                provider,
                "--model",
                model,
            ])
            .clone(),
        )
        .unwrap()
    }

    fn saved_path(outcome: SaveOutcome) -> (PathBuf, Vec<String>) {
        match outcome {
            SaveOutcome::Saved { path, notes } => (path, notes),
            SaveOutcome::Refused(refusal) => {
                panic!("expected save, got refusal: {}", refusal.message)
            }
        }
    }

    fn refused_message(outcome: SaveOutcome) -> String {
        match outcome {
            SaveOutcome::Refused(refusal) => refusal.message,
            SaveOutcome::Saved { path, .. } => {
                panic!("expected refusal, saved to {}", path.display())
            }
        }
    }

    #[test]
    fn saves_into_the_owner_layer_and_preserves_unrelated_bytes() {
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let original = "default_preset = \"work\"\n\n[preset.work]\nprovider = \"ollama\"\nmodel = \"old\" # keep\nplanner_model = \"old\"\n\n[preset.other]\nmodel = \"untouched\"\n";
        let path = write_layer_in(workspace.path(), ".commandagent", original, 0o644);
        let config = session(workspace.path(), "ollama", "new");
        let (saved, notes) = saved_path(save_setting(
            workspace.path(),
            Some(home.path()),
            None,
            false,
            &config,
            SettingKey::Model,
            "new",
        ));
        assert_eq!(saved, path);
        assert_eq!(mode_of(&path), 0o600);
        assert!(notes.iter().any(|note| note.contains("0600")), "{notes:?}");
        let updated = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            updated,
            "default_preset = \"work\"\n\n[preset.work]\nprovider = \"ollama\"\nmodel = \"new\" # keep\nplanner_model = \"old\"\n\n[preset.other]\nmodel = \"untouched\"\n"
        );
    }

    #[test]
    fn workspace_owner_wins_over_home_and_home_owner_works_when_workspace_has_none() {
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let ws_body = "default_preset = \"work\"\n\n[preset.work]\nprovider = \"ollama\"\nmodel = \"ws-old\"\n";
        let home_body = "default_preset = \"work\"\n\n[preset.work]\nprovider = \"ollama\"\nmodel = \"home-old\"\n";
        let ws_path = write_layer(workspace.path(), ws_body);
        let home_path = write_layer_in(home.path(), ".commandagent", home_body, 0o600);
        let config = session(workspace.path(), "ollama", "new");
        let (saved, _) = saved_path(save_setting(
            workspace.path(),
            Some(home.path()),
            None,
            false,
            &config,
            SettingKey::Model,
            "new",
        ));
        assert_eq!(saved, ws_path);
        assert!(
            std::fs::read_to_string(&ws_path)
                .unwrap()
                .contains("\"new\"")
        );
        assert_eq!(std::fs::read_to_string(&home_path).unwrap(), home_body);

        let workspace2 = tempfile::tempdir().unwrap();
        let home2 = tempfile::tempdir().unwrap();
        let home_path2 = write_layer_in(
            home2.path(),
            ".commandagent",
            "default_preset = \"home\"\n\n[preset.home]\nprovider = \"ollama\"\nmodel = \"old\"\n",
            0o600,
        );
        let config2 = session(workspace2.path(), "ollama", "new");
        let (saved2, _) = saved_path(save_setting(
            workspace2.path(),
            Some(home2.path()),
            None,
            false,
            &config2,
            SettingKey::Model,
            "new",
        ));
        assert_eq!(saved2, home_path2);
        assert!(
            std::fs::read_to_string(&home_path2)
                .unwrap()
                .contains("\"new\"")
        );
    }

    #[test]
    fn refuses_anvil_owners_and_missing_presets_with_a_snippet() {
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let anvil_body =
            "default_preset = \"work\"\n\n[preset.work]\nprovider = \"ollama\"\nmodel = \"old\"\n";
        let anvil_path = write_layer_in(home.path(), ".anvil", anvil_body, 0o600);
        let config = session(workspace.path(), "ollama", "new");
        let message = refused_message(save_setting(
            workspace.path(),
            Some(home.path()),
            None,
            false,
            &config,
            SettingKey::Model,
            "new",
        ));
        assert!(message.contains("anvil"), "{message}");
        assert!(message.contains("[preset.work]"), "{message}");
        assert!(message.contains("model = \"new\""), "{message}");
        assert_eq!(std::fs::read_to_string(&anvil_path).unwrap(), anvil_body);

        let workspace2 = tempfile::tempdir().unwrap();
        let home2 = tempfile::tempdir().unwrap();
        let path = write_layer(workspace2.path(), "default_preset = \"missing\"\n");
        let config2 = session(workspace2.path(), "ollama", "new");
        let message = refused_message(save_setting(
            workspace2.path(),
            Some(home2.path()),
            None,
            false,
            &config2,
            SettingKey::Model,
            "new",
        ));
        assert!(message.contains("not defined"), "{message}");
        assert!(message.contains("[preset.missing]"), "{message}");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "default_preset = \"missing\"\n"
        );
    }

    #[test]
    fn refuses_env_references_in_the_owner_or_another_layer_with_both_paths() {
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let owner_body = "[preset.work]\nprovider = \"ollama\"\nmodel = \"old\"\n";
        let owner_path = write_layer(workspace.path(), owner_body);
        let home_body = "# ${SECRET_TOKEN}\n[preset.other]\nmodel = \"x\"\n";
        let home_path = write_layer_in(home.path(), ".commandagent", home_body, 0o600);
        let config = session(workspace.path(), "ollama", "new");
        let message = refused_message(save_setting(
            workspace.path(),
            Some(home.path()),
            Some("work"),
            false,
            &config,
            SettingKey::Model,
            "new",
        ));
        assert!(
            message.contains(&home_path.display().to_string()),
            "{message}"
        );
        assert!(
            message.contains(&owner_path.display().to_string()),
            "{message}"
        );
        assert!(message.contains("[preset.work]"), "{message}");
        assert_eq!(std::fs::read_to_string(&owner_path).unwrap(), owner_body);
        assert_eq!(std::fs::read_to_string(&home_path).unwrap(), home_body);

        let workspace2 = tempfile::tempdir().unwrap();
        let home2 = tempfile::tempdir().unwrap();
        let owner_body2 = "[preset.work]\nprovider = \"ollama\"\nmodel = \"${OLD}\"\n";
        let owner_path2 = write_layer(workspace2.path(), owner_body2);
        let config2 = session(workspace2.path(), "ollama", "new");
        let message = refused_message(save_setting(
            workspace2.path(),
            Some(home2.path()),
            Some("work"),
            false,
            &config2,
            SettingKey::Model,
            "new",
        ));
        assert!(message.contains("environment reference"), "{message}");
        assert_eq!(std::fs::read_to_string(&owner_path2).unwrap(), owner_body2);
    }

    #[test]
    fn cross_key_validation_rejects_settings_that_would_break_the_next_start() {
        // OpenAI strict ID.
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let body = "default_preset = \"work\"\n\n[preset.work]\nprovider = \"openai\"\nmodel = \"gpt-5.6-terra\"\nplanner_provider = \"openai\"\nplanner_model = \"gpt-5.6-terra\"\n";
        let path = write_layer(workspace.path(), body);
        let config = session(workspace.path(), "ollama", "gpt-5.6");
        let message = refused_message(save_setting(
            workspace.path(),
            Some(home.path()),
            None,
            false,
            &config,
            SettingKey::Model,
            "gpt-5.6",
        ));
        assert!(message.contains("next start fail"), "{message}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), body);

        // classifier_disable_thinking requires an openai-compatible role.
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let body = "default_preset = \"work\"\n\n[preset.work]\nprovider = \"openai-compatible\"\nbase_url = \"http://127.0.0.1:9/v1\"\nmodel = \"m\"\nclassifier_disable_thinking = true\n";
        let path = write_layer(workspace.path(), body);
        let config = session(workspace.path(), "ollama", "m");
        let message = refused_message(save_setting(
            workspace.path(),
            Some(home.path()),
            None,
            false,
            &config,
            SettingKey::Provider,
            "ollama",
        ));
        assert!(message.contains("openai-compatible"), "{message}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), body);

        // openrouter_provider requires an openai-compatible role.
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let body = "default_preset = \"work\"\n\n[preset.work]\nprovider = \"openai-compatible\"\nbase_url = \"http://127.0.0.1:9/v1\"\nmodel = \"m\"\nopenrouter_provider = { only = [\"openrouter\"] }\n";
        let path = write_layer(workspace.path(), body);
        let config = session(workspace.path(), "ollama", "m");
        let message = refused_message(save_setting(
            workspace.path(),
            Some(home.path()),
            None,
            false,
            &config,
            SettingKey::Provider,
            "ollama",
        ));
        assert!(message.contains("openrouter_provider"), "{message}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), body);

        // compatible_reasoning_replay requires an openai-compatible role.
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let body = "default_preset = \"work\"\n\n[preset.work]\nprovider = \"openai-compatible\"\nbase_url = \"http://127.0.0.1:9/v1\"\nmodel = \"m\"\ncompatible_reasoning_replay = true\n";
        let path = write_layer(workspace.path(), body);
        let config = session(workspace.path(), "ollama", "m");
        let message = refused_message(save_setting(
            workspace.path(),
            Some(home.path()),
            None,
            false,
            &config,
            SettingKey::Provider,
            "ollama",
        ));
        assert!(message.contains("compatible_reasoning_replay"), "{message}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), body);

        // planner_provider without planner_model fails resolution.
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let body = "default_preset = \"work\"\n\n[preset.work]\nprovider = \"ollama\"\nmodel = \"m\"\nplanner_provider = \"gemini\"\n";
        let path = write_layer(workspace.path(), body);
        let config = session(workspace.path(), "ollama", "m2");
        let message = refused_message(save_setting(
            workspace.path(),
            Some(home.path()),
            None,
            false,
            &config,
            SettingKey::Model,
            "m2",
        ));
        assert!(message.contains("planner-model"), "{message}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), body);
    }

    #[test]
    fn creates_home_config_with_default_preset_and_mode_0600_when_no_preset_is_active() {
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let config = session(workspace.path(), "ollama", "fresh");
        let (saved, notes) = saved_path(save_setting(
            workspace.path(),
            Some(home.path()),
            None,
            false,
            &config,
            SettingKey::Model,
            "fresh",
        ));
        assert_eq!(saved, home.path().join(".commandagent").join("config.toml"));
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(
            std::fs::read_to_string(&saved).unwrap(),
            "default_preset = \"default\"\n\n[preset.default]\nprovider = \"ollama\"\nmodel = \"fresh\"\n"
        );
        assert_eq!(mode_of(&saved), 0o600);
        assert_eq!(mode_of(saved.parent().unwrap()), 0o700);
    }

    #[test]
    fn rule_two_uses_openai_compatible_draft_and_warns_about_workspace_default() {
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let workspace_body = "[preset.default]\nprovider = \"ollama\"\nmodel = \"${UNEXPANDED}\"\n";
        let workspace_path = write_layer(workspace.path(), workspace_body);
        let config = session(workspace.path(), "ollama", "fresh");
        let (saved, notes) = saved_path(save_setting(
            workspace.path(),
            Some(home.path()),
            None,
            false,
            &config,
            SettingKey::Model,
            "fresh",
        ));
        assert!(
            notes.iter().any(|note| note.contains("[preset.default]")
                && note.contains(&workspace_path.display().to_string())),
            "{notes:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&workspace_path).unwrap(),
            workspace_body
        );
        assert!(
            std::fs::read_to_string(&saved)
                .unwrap()
                .contains("default_preset = \"default\"")
        );

        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let parsed = crate::provider_cli::parse_from([
            "commandagent",
            "--cwd",
            workspace.path().to_str().unwrap(),
            "--no-preset",
            "--provider",
            "openai-compatible",
            "--base-url",
            "http://127.0.0.1:9/v1",
            "--model",
            "fresh",
        ])
        .unwrap();
        let config =
            Config::from_cli_with_provider_options(parsed.cli, parsed.provider_options).unwrap();
        let (saved, _) = saved_path(save_setting(
            workspace.path(),
            Some(home.path()),
            None,
            false,
            &config,
            SettingKey::Model,
            "fresh",
        ));
        let text = std::fs::read_to_string(&saved).unwrap();
        assert!(text.contains("provider = \"openai-compatible\""), "{text}");
        assert!(text.contains("base_url = \"http://127.0.0.1:9\""), "{text}");
    }

    #[test]
    fn rule_three_refuses_an_existing_home_config_without_a_preset() {
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let body = "[preset.other]\nprovider = \"ollama\"\nmodel = \"old\"\n";
        let path = write_layer_in(home.path(), ".commandagent", body, 0o600);
        let config = session(workspace.path(), "ollama", "fresh");
        let message = refused_message(save_setting(
            workspace.path(),
            Some(home.path()),
            None,
            false,
            &config,
            SettingKey::Model,
            "fresh",
        ));
        assert!(message.contains("already exists"), "{message}");
        assert!(message.contains("--init"), "{message}");
        assert!(message.contains("--preset"), "{message}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), body);
    }

    #[test]
    fn rule_four_requires_an_active_preset_even_when_home_has_no_config() {
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let config = session(workspace.path(), "ollama", "fresh");
        let message = refused_message(save_setting(
            workspace.path(),
            Some(home.path()),
            None,
            true,
            &config,
            SettingKey::Model,
            "fresh",
        ));
        assert!(message.contains("--no-preset"), "{message}");
        assert!(!home.path().join(".commandagent").exists());
    }

    #[test]
    fn home_none_and_relative_home_only_allow_a_workspace_owner() {
        let workspace = tempfile::tempdir().unwrap();
        let body =
            "default_preset = \"work\"\n\n[preset.work]\nprovider = \"ollama\"\nmodel = \"old\"\n";
        let path = write_layer(workspace.path(), body);
        let config = session(workspace.path(), "ollama", "new");
        let (saved, _) = saved_path(save_setting(
            workspace.path(),
            None,
            None,
            false,
            &config,
            SettingKey::Model,
            "new",
        ));
        assert_eq!(saved, path);

        let workspace2 = tempfile::tempdir().unwrap();
        let config2 = session(workspace2.path(), "ollama", "fresh");
        let relative = Path::new("relative-home");
        let message = refused_message(save_setting(
            workspace2.path(),
            Some(relative),
            None,
            false,
            &config2,
            SettingKey::Model,
            "fresh",
        ));
        assert!(message.contains("HOME"), "{message}");
    }

    #[test]
    fn an_unsafe_higher_layer_refuses_without_falling_through_to_the_owner() {
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let home_body =
            "default_preset = \"work\"\n\n[preset.work]\nprovider = \"ollama\"\nmodel = \"old\"\n";
        let home_path = write_layer_in(home.path(), ".commandagent", home_body, 0o600);
        let dir = workspace.path().join(".commandagent");
        std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        std::os::unix::fs::symlink(&home_path, dir.join("config.toml")).unwrap();
        let config = session(workspace.path(), "ollama", "new");
        let message = refused_message(save_setting(
            workspace.path(),
            Some(home.path()),
            None,
            false,
            &config,
            SettingKey::Model,
            "new",
        ));
        assert!(
            message.contains(&dir.join("config.toml").display().to_string()),
            "{message}"
        );
        assert!(message.contains("symlink"), "{message}");
        assert_eq!(std::fs::read_to_string(&home_path).unwrap(), home_body);
    }

    #[test]
    fn an_oversized_layer_is_refused() {
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let session_ws = tempfile::tempdir().unwrap();
        let config = session(session_ws.path(), "ollama", "new");
        let dir = workspace.path().join(".commandagent");
        std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let path = dir.join("config.toml");
        let bytes = vec![b'#'; crate::sensitive_data::MAX_DOTENV_BYTES + 1];
        std::fs::write(&path, &bytes).unwrap();
        chmod_path(&path, 0o600);
        let message = refused_message(save_setting(
            workspace.path(),
            Some(home.path()),
            None,
            false,
            &config,
            SettingKey::Model,
            "new",
        ));
        assert!(message.contains("size limit"), "{message}");
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }

    #[test]
    fn an_extends_child_updates_its_own_layer_and_resolves_the_parent() {
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let ws_body =
            "default_preset = \"child\"\n\n[preset.child]\nextends = \"base\"\nmodel = \"old\"\n";
        let home_body = "[preset.base]\nprovider = \"ollama\"\nmodel = \"base-model\"\nplanner_provider = \"ollama\"\nplanner_model = \"base-planner\"\n";
        let ws_path = write_layer(workspace.path(), ws_body);
        let home_path = write_layer_in(home.path(), ".commandagent", home_body, 0o600);
        let config = session(workspace.path(), "ollama", "new");
        let (saved, _) = saved_path(save_setting(
            workspace.path(),
            Some(home.path()),
            None,
            false,
            &config,
            SettingKey::Model,
            "new",
        ));
        assert_eq!(saved, ws_path);
        assert!(
            std::fs::read_to_string(&ws_path)
                .unwrap()
                .contains("\"new\"")
        );
        assert_eq!(std::fs::read_to_string(&home_path).unwrap(), home_body);
    }

    #[test]
    fn rule_two_ignores_workspace_env_references_and_leaves_staging_unchanged() {
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let session_ws = tempfile::tempdir().unwrap();
        let body =
            "[preset.default]\nprovider = \"ollama\"\nmodel = \"${ISSUE1366_UNSET_ENV_REF}\"\n";
        let workspace_path = write_layer(workspace.path(), body);
        let config = session(session_ws.path(), "ollama", "fresh");
        crate::sensitive_data::config_staging::begin();
        assert!(
            crate::sensitive_data::config_staging::register_plain(
                "ISSUE1366_STAGED_SENTINEL_VALUE"
            )
            .is_ok()
        );
        let before_scrub =
            crate::sensitive_data::config_staging_scrub("ISSUE1366_STAGED_SENTINEL_VALUE");
        assert_ne!(before_scrub, "ISSUE1366_STAGED_SENTINEL_VALUE");
        let (saved, _) = saved_path(save_setting(
            workspace.path(),
            Some(home.path()),
            None,
            false,
            &config,
            SettingKey::Model,
            "fresh",
        ));
        assert_eq!(
            std::fs::read_to_string(&saved).unwrap(),
            "default_preset = \"default\"\n\n[preset.default]\nprovider = \"ollama\"\nmodel = \"fresh\"\n"
        );
        assert_eq!(std::fs::read_to_string(&workspace_path).unwrap(), body);
        assert_eq!(
            crate::sensitive_data::config_staging_scrub("ISSUE1366_STAGED_SENTINEL_VALUE"),
            before_scrub
        );
        let staged = crate::sensitive_data::config_staging::take();
        assert_eq!(staged.len(), 1);
    }

    #[test]
    fn default_preset_change_before_the_lock_is_changed() {
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let session_ws = tempfile::tempdir().unwrap();
        let home_body = "default_preset = \"work\"\n\n[preset.work]\nprovider = \"ollama\"\nmodel = \"old\"\n\n[preset.other]\nprovider = \"ollama\"\nmodel = \"other\"\n";
        let home_path = write_layer_in(home.path(), ".commandagent", home_body, 0o600);
        let config = session(session_ws.path(), "ollama", "new");
        let hook_path = home_path.clone();
        let before_lock = move || {
            let text = std::fs::read_to_string(&hook_path).unwrap();
            let changed =
                text.replacen("default_preset = \"work\"", "default_preset = \"other\"", 1);
            std::fs::write(&hook_path, changed).unwrap();
        };
        let ops = secure_fs::ReplaceOps {
            before_lock: Some(&before_lock),
            ..secure_fs::ReplaceOps::default()
        };
        let outcome = save_setting_unix_with(
            workspace.path(),
            Some(home.path()),
            None,
            false,
            &config,
            SettingKey::Model,
            "new",
            &ops,
            &secure_fs::CreateOps::default(),
        );
        let message = refused_message(outcome);
        assert!(message.contains("changed while saving"), "{message}");
        let text = std::fs::read_to_string(&home_path).unwrap();
        assert!(text.contains("default_preset = \"other\""), "{text}");
        assert!(text.contains("model = \"old\""), "{text}");
        assert!(!text.contains("model = \"new\""), "{text}");
    }

    #[test]
    fn extends_parent_env_reference_refuses_once_with_snippet_and_keeps_staging() {
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let session_ws = tempfile::tempdir().unwrap();
        let ws_body =
            "default_preset = \"child\"\n\n[preset.child]\nextends = \"base\"\nmodel = \"old\"\n";
        let home_body =
            "[preset.base]\nprovider = \"ollama\"\nmodel = \"${ISSUE1366_PARENT_ENV}\"\n";
        let ws_path = write_layer(workspace.path(), ws_body);
        let home_path = write_layer_in(home.path(), ".commandagent", home_body, 0o600);
        let config = session(session_ws.path(), "ollama", "new");
        crate::sensitive_data::config_staging::begin();
        assert!(
            crate::sensitive_data::config_staging::register_plain(
                "ISSUE1366_STAGED_SENTINEL_VALUE"
            )
            .is_ok()
        );
        let before_scrub =
            crate::sensitive_data::config_staging_scrub("ISSUE1366_STAGED_SENTINEL_VALUE");
        let message = refused_message(save_setting(
            workspace.path(),
            Some(home.path()),
            None,
            false,
            &config,
            SettingKey::Model,
            "new",
        ));
        assert!(
            message.contains(&home_path.display().to_string()),
            "{message}"
        );
        assert!(
            message.contains(&ws_path.display().to_string()),
            "{message}"
        );
        assert!(message.contains("environment reference"), "{message}");
        assert_eq!(
            message.matches("To apply it manually").count(),
            1,
            "{message}"
        );
        assert_eq!(std::fs::read_to_string(&ws_path).unwrap(), ws_body);
        assert_eq!(std::fs::read_to_string(&home_path).unwrap(), home_body);
        assert_eq!(
            crate::sensitive_data::config_staging_scrub("ISSUE1366_STAGED_SENTINEL_VALUE"),
            before_scrub
        );
        let staged = crate::sensitive_data::config_staging::take();
        assert_eq!(staged.len(), 1);
    }

    #[test]
    fn a_fifo_higher_layer_refuses_without_falling_through() {
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let session_ws = tempfile::tempdir().unwrap();
        let ws_dir = workspace.path().join(".commandagent");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&ws_dir)
            .unwrap();
        let ws_path = ws_dir.join("config.toml");
        make_fifo(&ws_path);
        let home_body =
            "default_preset = \"work\"\n\n[preset.work]\nprovider = \"ollama\"\nmodel = \"old\"\n";
        let home_path = write_layer_in(home.path(), ".commandagent", home_body, 0o600);
        let config = session(session_ws.path(), "ollama", "new");
        let message = refused_message(save_setting(
            workspace.path(),
            Some(home.path()),
            None,
            false,
            &config,
            SettingKey::Model,
            "new",
        ));
        assert!(
            message.contains(&ws_path.display().to_string()),
            "{message}"
        );
        assert!(message.contains("regular file"), "{message}");
        assert_eq!(std::fs::read_to_string(&home_path).unwrap(), home_body);
    }

    #[test]
    fn rule_two_conflict_refuses_with_fragment_and_keeps_the_existing_file() {
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let session_ws = tempfile::tempdir().unwrap();
        let config = session(session_ws.path(), "ollama", "fresh");
        let create_ops = secure_fs::CreateOps {
            write: None,
            rename: Some(conflicting_rename),
        };
        let outcome = save_setting_unix_with(
            workspace.path(),
            Some(home.path()),
            None,
            false,
            &config,
            SettingKey::Model,
            "fresh",
            &secure_fs::ReplaceOps::default(),
            &create_ops,
        );
        let message = refused_message(outcome);
        assert!(message.contains("already exists"), "{message}");
        assert!(message.contains("Add this fragment manually"), "{message}");
        assert!(
            message.contains("default_preset = \"default\""),
            "{message}"
        );
        assert!(message.contains("model = \"fresh\""), "{message}");
        let dir = home.path().join(".commandagent");
        let path = dir.join("config.toml");
        assert_eq!(std::fs::read(&path).unwrap(), b"existing by someone else");
        let leftovers: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn saves_anthropic_provider_into_the_owner_layer_and_preserves_other_lines() {
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let original = "default_preset = \"work\"\n\n[preset.work]\nprovider = \"ollama\"\nmodel = \"claude-x\" # keep\nplanner_model = \"old\"\n\n[preset.other]\nprovider = \"ollama\"\nmodel = \"untouched\"\n";
        let path = write_layer_in(workspace.path(), ".commandagent", original, 0o600);
        let config = session(workspace.path(), "anthropic", "claude-x");
        let (saved, _notes) = saved_path(save_setting(
            workspace.path(),
            Some(home.path()),
            None,
            false,
            &config,
            SettingKey::Provider,
            "anthropic",
        ));
        assert_eq!(saved, path);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "default_preset = \"work\"\n\n[preset.work]\nprovider = \"anthropic\"\nmodel = \"claude-x\" # keep\nplanner_model = \"old\"\n\n[preset.other]\nprovider = \"ollama\"\nmodel = \"untouched\"\n"
        );
    }

    #[test]
    fn saves_every_existing_provider_value_into_the_owner_layer() {
        let cases = [
            ("ollama", "m", ""),
            ("lm-studio", "m", ""),
            (
                "openai-compatible",
                "m",
                "base_url = \"http://127.0.0.1:9/v1\"\n",
            ),
            ("openai", "gpt-5.6-terra", ""),
            ("gemini", "m", ""),
        ];
        for (provider, model, extra) in cases {
            let workspace = tempfile::tempdir().unwrap();
            let home = tempfile::tempdir().unwrap();
            let original = format!(
                "default_preset = \"work\"\n\n[preset.work]\nprovider = \"ollama\"\n{extra}model = \"{model}\"\n\n[preset.other]\nmodel = \"untouched\"\n"
            );
            let path = write_layer_in(workspace.path(), ".commandagent", &original, 0o600);
            let config = session(workspace.path(), "ollama", model);
            let (saved, _notes) = saved_path(save_setting(
                workspace.path(),
                Some(home.path()),
                None,
                false,
                &config,
                SettingKey::Provider,
                provider,
            ));
            assert_eq!(saved, path, "{provider}");
            let expected = original.replace(
                "provider = \"ollama\"",
                &format!("provider = \"{provider}\""),
            );
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                expected,
                "{provider}"
            );
        }
    }
}
