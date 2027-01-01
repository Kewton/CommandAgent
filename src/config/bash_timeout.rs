//! The time limit of a Bash command of the model (Issue #1661).
//!
//! `--bash-timeout-secs`, `COMMANDAGENT_BASH_TIMEOUT_SECS`, the preset key
//! `bash_timeout_secs`, then 180 seconds. A wrong value is a configuration
//! error in each of the three sources, also when another source wins.
//!
//! The resolved value is installed for the run's thread, as the recoverable
//! tool error limit is, so that every existing `Config` and
//! `ConfigFieldSources` literal keeps compiling.

use std::cell::RefCell;
use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use crate::cli::Cli;

use super::{default_preset, parse_string_value, parse_u64_value, strip_toml_comment};

pub const PRESET_KEY: &str = "bash_timeout_secs";
pub const ENV_NAME: &str = "COMMANDAGENT_BASH_TIMEOUT_SECS";
pub const DEFAULT_SECS: u64 = 180;

/// The configured limit and where it came from: `flag`, `env`,
/// `preset:<name>`, or `default`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    secs: u64,
    source: String,
}

impl Default for Resolved {
    fn default() -> Self {
        Self {
            secs: DEFAULT_SECS,
            source: "default".to_string(),
        }
    }
}

impl Resolved {
    pub fn secs(&self) -> u64 {
        self.secs
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    pub fn limit(&self) -> Duration {
        Duration::from_secs(self.secs)
    }
}

/// Which bound gave a call its limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitBound {
    Configured,
    StepTime,
}

/// The limit of one Bash call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallLimit {
    limit: Duration,
    bound: LimitBound,
}

impl Default for CallLimit {
    fn default() -> Self {
        Self::configured(Duration::from_secs(DEFAULT_SECS))
    }
}

impl CallLimit {
    pub fn configured(limit: Duration) -> Self {
        Self {
            limit,
            bound: LimitBound::Configured,
        }
    }

    /// The smaller of the configured limit and the time left for the step.
    pub fn within_step(configured: Duration, step_remaining: Duration) -> Self {
        if step_remaining < configured {
            Self {
                limit: step_remaining,
                bound: LimitBound::StepTime,
            }
        } else {
            Self::configured(configured)
        }
    }

    pub fn limit(&self) -> Duration {
        self.limit
    }

    pub fn bound(&self) -> LimitBound {
        self.bound
    }

    /// The outcome summary of a command that this limit stopped.
    pub(crate) fn timeout_summary(&self) -> String {
        let bound = match self.bound {
            LimitBound::Configured => "configured limit",
            LimitBound::StepTime => "time left for the step",
        };
        format!(
            "command_timeout: command timed out after {} ms ({bound})",
            self.limit.as_millis()
        )
    }
}

thread_local! {
    static INSTALLED: RefCell<Resolved> = RefCell::new(Resolved::default());
}

/// The limit of the run whose configuration was accepted on this thread.
pub fn installed() -> Resolved {
    INSTALLED.with(|cell| cell.borrow().clone())
}

/// Set this thread's configured limit without a command line.
#[cfg(test)]
pub(crate) fn install_for_test(secs: u64) {
    INSTALLED.with(|cell| cell.borrow_mut().secs = secs);
}

/// Resolve every source and install the winner for this thread.
pub(super) fn install(cli: &Cli, workspace_root: &Path) -> anyhow::Result<()> {
    let selected = default_preset::resolve_effective_preset_name(
        workspace_root,
        cli.preset.as_deref(),
        cli.no_preset,
    )?;
    let preset = selected
        .map(|name| preset_value(workspace_root, &name, &mut Vec::new()))
        .transpose()?
        .flatten();
    let environment = crate::env_compat::var_os(ENV_NAME);
    let resolved = resolve(cli.bash_timeout_secs, environment, preset)?;
    INSTALLED.with(|cell| *cell.borrow_mut() = resolved);
    Ok(())
}

/// CLI > environment > preset > default. The environment value is checked
/// also when the flag wins. The flag is checked by the argument parser and
/// the preset value where it was read.
fn resolve(
    flag: Option<u64>,
    environment: Option<OsString>,
    preset: Option<Resolved>,
) -> anyhow::Result<Resolved> {
    let environment = environment.map(parse_environment).transpose()?;
    let sourced = |secs, source: &str| Resolved {
        secs,
        source: source.to_string(),
    };
    Ok(flag
        .map(|secs| sourced(secs, "flag"))
        .or_else(|| environment.map(|secs| sourced(secs, "env")))
        .or(preset)
        .unwrap_or_default())
}

/// The value is never echoed.
fn parse_environment(value: OsString) -> anyhow::Result<u64> {
    value
        .to_str()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|secs| *secs > 0)
        .ok_or_else(|| {
            anyhow::anyhow!("{ENV_NAME} must be a positive integer (the value is not shown)")
        })
}

/// Validate and return the preset key value. The value is never echoed.
pub(super) fn parse_preset_value(
    path: &Path,
    line_no: usize,
    full_key: &str,
    value: &str,
) -> anyhow::Result<u64> {
    let secs = parse_u64_value(path, line_no, full_key, value)?;
    if secs == 0 {
        anyhow::bail!(
            "{}:{} {full_key} must be a positive integer (the value is not shown)",
            path.display(),
            line_no
        );
    }
    Ok(secs)
}

/// The key of the selected preset or of the presets it extends, read from the
/// files as `cold_start` reads its key.
fn preset_value(
    root: &Path,
    name: &str,
    chain: &mut Vec<String>,
) -> anyhow::Result<Option<Resolved>> {
    if chain.iter().any(|entry| entry == name) {
        return Ok(None);
    }
    chain.push(name.to_string());
    let mut secs = None;
    let mut parent = None;
    for path in super::config_paths(root) {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let mut in_section = false;
        for (index, raw_line) in text.lines().enumerate() {
            let line = strip_toml_comment(raw_line).trim();
            if let Some(section) = line
                .strip_prefix('[')
                .and_then(|line| line.strip_suffix(']'))
            {
                in_section = section.trim().strip_prefix("preset.").map(str::trim) == Some(name);
                continue;
            }
            if !in_section {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let (key, value) = (key.trim(), value.trim());
            let full_key = format!("preset.{name}.{key}");
            if key == PRESET_KEY && secs.is_none() {
                secs = Some(parse_preset_value(&path, index + 1, &full_key, value)?);
            } else if key == "extends" && parent.is_none() {
                parent = Some(parse_string_value(&path, index + 1, &full_key, value)?);
            }
        }
    }
    let result = match (secs, parent) {
        (Some(secs), _) => Some(Resolved {
            secs,
            source: format!("preset:{name}"),
        }),
        (None, Some(parent)) => preset_value(root, &parent, chain)?,
        (None, None) => None,
    };
    chain.pop();
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preset() -> Option<Resolved> {
        Some(Resolved {
            secs: 7,
            source: "preset:t".to_string(),
        })
    }

    fn shown(flag: Option<u64>, environment: Option<&str>, preset: Option<Resolved>) -> String {
        let resolved = resolve(flag, environment.map(OsString::from), preset).unwrap();
        format!("{} {}", resolved.secs, resolved.source)
    }

    #[test]
    fn flag_environment_preset_default_in_this_order() {
        assert_eq!(shown(None, None, None), "180 default");
        assert_eq!(shown(None, None, preset()), "7 preset:t");
        assert_eq!(shown(None, Some(" 8 "), preset()), "8 env");
        assert_eq!(shown(Some(9), Some("8"), preset()), "9 flag");
    }

    #[test]
    fn a_wrong_environment_value_is_an_error_also_when_the_flag_wins() {
        for value in ["", "0", "-1", "1.5", "abc"] {
            for flag in [None, Some(5)] {
                let error = resolve(flag, Some(OsString::from(value)), preset()).unwrap_err();
                assert!(error.to_string().contains(ENV_NAME), "{error}");
            }
        }
    }

    #[test]
    fn the_time_left_for_the_step_wins_only_when_it_is_shorter() {
        let configured = Duration::from_secs(2);
        let shorter = CallLimit::within_step(configured, Duration::from_secs(1));
        assert_eq!(shorter.limit(), Duration::from_secs(1));
        assert_eq!(shorter.bound(), LimitBound::StepTime);
        for left in [configured, Duration::MAX] {
            let limit = CallLimit::within_step(configured, left);
            assert_eq!(limit, CallLimit::configured(configured));
        }
    }
}
