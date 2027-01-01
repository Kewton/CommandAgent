//! Where a run comes in under a wallet, and every way out of one that nothing could count.
//!
//! With `COMMANDAGENT_RUN_BUDGET` absent, every function here returns before it reads anything
//! else: no operator root, no policy, no clock, no ledger. That is off, and off is as it was.
//!
//! With it present, a run that uses the write sandbox opens its wallet here, once, after the sandbox
//! is installed and applied: the ID from the variable, the operator's declaration from
//! `<operator root>/run-budgets/<id>.json` read with a bound and no link followed, the system clock,
//! the entry the run asked for, and the policy of the sandbox applied on it. The handle goes on the
//! run's configuration, and every clone of it carries the one wallet.
//!
//! An entry whose sends no wallet can count is refused before it sends: a workflow, a model probe,
//! request-pattern routing, the GUI's delegated runs and its model discovery, the CLI's model
//! completion, the doctor's provider checks, the startup probe, and a run with the OS sandbox off.
//! So is a key whose variable a command of the run would inherit. Bash's own network is not the
//! wallet's to count: the limit is on the provider calls this program makes.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::admission::RUN_BUDGET_ENV;
use super::clock::SystemBudgetClock;
use super::ledger::{CommandWrites, LedgerEntry, LedgerOpen, LedgerRefusal};
use super::ledger_v2::LedgerOpenV2;
use super::policy::{PolicyRefusal, RunBudgetPolicy, valid_budget_id};
use super::policy_v2::{PolicyV2Refusal, RunBudgetPolicyV2, names_protocol_v2};
use super::transport::RunBudgetHandle;
use crate::config::{Action, Config};
use crate::tools::os_sandbox::SandboxMode;

/// Where the operator's declarations are, under the operator root.
const POLICY_DIRECTORY: &str = "run-budgets";
/// One byte past the largest declaration, so a larger one is seen and refused as too large.
const MOST_POLICY_BYTES_READ: u64 = (1 << 20) + 1;

/// A way a run sends that no wallet counts. Fixed words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unmetered {
    Workflow,
    ModelProbe,
    RequestPattern,
    GuiSend,
    ModelCompletion,
    ProviderCheck,
    StartupProbe,
    KevSidecar,
}

/// Why an entry did not go on. Fixed words only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EntryRefusal {
    Unmetered(Unmetered),
    /// The OS sandbox is off, so nothing keeps the run's commands from the wallet.
    SandboxOff,
    /// The variable of the provider key is one a command of the run inherits.
    KeyReachesCommands,
    /// The variable of the provider key is one the run budget is controlled by. On macOS the
    /// start hands a key's variable over and takes it out of the environment, so the control
    /// would be gone where it is read.
    KeyIsControl,
    InvalidBudgetId,
    /// No operator root is set, or it is not an absolute path.
    NoOperatorRoot,
    PolicyUnreadable,
    /// The declaration is somewhere a command of the run can write.
    PolicyInCommandReach,
    Policy(PolicyRefusal),
    /// A `run-budget.policy/v2` declaration the v2 decoder refused.
    PolicyV2(PolicyV2Refusal),
    /// No sandbox is applied on the run, so no place can be judged out of its commands' reach.
    NoSandboxPolicy,
    Wallet(LedgerRefusal),
}

impl std::fmt::Display for EntryRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "the run budget refused the entry: {self:?}")
    }
}

impl std::error::Error for EntryRefusal {}

/// Whether a wallet is selected: the variable is in this process's environment, whatever its
/// value. An empty value, or one that is not text, is a selection too, and the ID read from it is
/// refused, so a selection that cannot be read never turns into off. Off is the variable's
/// absence and nothing else. Only whether it is present is read here, never the value.
///
/// On macOS the command line's start takes a provider key's variable out of the environment. What
/// the start holds is not read here: a key named as a control of the run budget is refused by its
/// name before anything could send instead. [`refuse_a_control_the_start_takes`] judges what the
/// start took, for a run, the doctor's provider checks, and the shell's model completion;
/// [`refuse_a_control_named_as_key`] judges the name the configuration kept, beside it.
pub(crate) fn selected() -> bool {
    std::env::var_os(RUN_BUDGET_ENV).is_some()
}

/// Every variable the run budget is controlled by, as `structured_budget` reads it: the selection
/// (`admission.rs`, read by [`selected`] and [`open_for_run`]) and the operator root the
/// declaration is read under (`artifact_contract_checks::CONFIG_ROOT_ENV`, read by
/// [`read_policy`]). `HOME`, which the sandbox's caches are found under, is refused as a key by
/// [`commands_inherit`] already.
const CONTROL_NAMES: [&str; 2] = [
    RUN_BUDGET_ENV,
    crate::planner::artifact_contract_checks::CONFIG_ROOT_ENV,
];

/// The provider key's variable may not be a control of the run budget, or the legacy spelling of
/// one, whether a wallet is selected or not: on macOS and Linux a selection under that name is
/// taken out of the environment before anything here could see it. Only names are compared;
/// nothing is read.
/// Off, a run is refused only when its key is named so.
pub(crate) fn refuse_a_control_named_as_key(config: &Config) -> Result<(), EntryRefusal> {
    refuse_a_control_named(
        config
            .openai_compatible
            .as_ref()
            .and_then(|compatible| compatible.api_key_env.as_deref()),
    )
}

/// What the command line's start took out of the environment may not be a control of the run
/// budget either. When the start says it took one, kept once when it took it, that is refused,
/// and no configuration read again later can answer otherwise: a preset's `api_key_env` is taken
/// even when no role of the run uses it, and the configuration then keeps no name at all. When it
/// says nothing (it took none, it took nothing out, or elsewhere than macOS and Linux), the name
/// it would take is found again and judged as before. Only names are read; no value is.
pub(crate) fn refuse_a_control_the_start_takes() -> Result<(), EntryRefusal> {
    refuse_a_control_taken_or_named(
        crate::startup_credentials::the_start_took_a_control(),
        the_name_the_start_takes,
    )
}

/// [`refuse_a_control_the_start_takes`], given whether the start said it took a control out, and
/// how to find the name again when it did not.
fn refuse_a_control_taken_or_named(
    took_a_control: bool,
    again: fn() -> Option<String>,
) -> Result<(), EntryRefusal> {
    if took_a_control {
        return Err(EntryRefusal::KeyIsControl);
    }
    refuse_a_control_named(again().as_deref())
}

/// Whether `name` is a control of the run budget or the legacy spelling of one. The start asks
/// this of the names it takes out; it says only yes or no, and no name travels.
pub(crate) fn is_a_control(name: &str) -> bool {
    CONTROL_NAMES
        .iter()
        .any(|control| crate::env_compat::matches_current_or_legacy(name, control))
}

/// The provider key's variable the command line's start takes out of the environment.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn the_name_the_start_takes() -> Option<String> {
    crate::startup_credentials::cli_api_key_env()
}

/// Elsewhere the start takes no variable out of the environment.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn the_name_the_start_takes() -> Option<String> {
    None
}

/// Whether `key` is a control of the run budget or the legacy spelling of one.
fn refuse_a_control_named(key: Option<&str>) -> Result<(), EntryRefusal> {
    match key {
        Some(name) if is_a_control(name) => Err(EntryRefusal::KeyIsControl),
        _ => Ok(()),
    }
}

/// Refuses a way out of the wallet when one is selected. With none selected it reads nothing more.
pub(crate) fn refuse(way: Unmetered) -> Result<(), EntryRefusal> {
    if selected() {
        return Err(EntryRefusal::Unmetered(way));
    }
    Ok(())
}

/// The GUI's delegated runs and its model discovery: the delegated CLI gets an environment of its
/// own, so the selection would not reach it, and a model list is a send no wallet counts.
pub fn refuse_unmetered_gui_send() -> anyhow::Result<()> {
    refuse(Unmetered::GuiSend).map_err(anyhow::Error::new)
}

/// A run with the OS sandbox off holds its commands nowhere.
pub(crate) fn refuse_sandbox_off(mode: SandboxMode) -> Result<(), EntryRefusal> {
    if selected() && mode == SandboxMode::Off {
        return Err(EntryRefusal::SandboxOff);
    }
    Ok(())
}

/// Opens the run's wallet, once, after the sandbox is installed. `uses_write_sandbox` is whether
/// the action runs commands under it: one that does not has no sandbox to judge a wallet by, and
/// opens none. A workflow opens none either: it is refused where it starts.
pub(crate) fn open_for_run(
    uses_write_sandbox: bool,
    config: &mut Config,
) -> Result<(), EntryRefusal> {
    open_noting(uses_write_sandbox, config, &mut |_| {})
}

/// [`open_for_run`], telling `touch` each thing it reads, in order, for a test that counts them.
fn open_noting(
    uses_write_sandbox: bool,
    config: &mut Config,
    touch: &mut dyn FnMut(&'static str),
) -> Result<(), EntryRefusal> {
    let Some((policy, writes)) =
        declared_for_run(uses_write_sandbox, config, CommandWrites::applied, touch)?
    else {
        return Ok(());
    };
    touch("clock");
    let clock = Arc::new(SystemBudgetClock::new());
    let entry = entry_of(config);
    touch("ledger");
    let explicit_profile = config.profile_explicit.then_some(config.profile.as_str());
    let handle = match policy {
        Declared::V1(policy) => RunBudgetHandle::open(LedgerOpen {
            policy: Arc::new(policy),
            workspace: &config.workspace_root,
            explicit_profile,
            entry,
            clock,
            command_writes: Some(writes),
        }),
        Declared::V2(policy) => RunBudgetHandle::open_responses(LedgerOpenV2 {
            policy: Arc::new(policy),
            workspace: &config.workspace_root,
            explicit_profile,
            entry,
            clock,
            command_writes: Some(writes),
        }),
    }
    .map_err(EntryRefusal::Wallet)?;
    config.field_sources.run_budget = Some(Arc::new(handle));
    Ok(())
}

/// Everything [`open_for_run`] judges before its clock and its wallet, in its order: whether a
/// wallet is selected and this entry opens one, the ID, the key's variable, the places commands of
/// the run can write (`writes`, asked only once those passed), and the declaration read from where
/// they cannot. `Ok(None)` opens none.
fn declared_for_run(
    uses_write_sandbox: bool,
    config: &Config,
    writes: impl FnOnce() -> Option<CommandWrites>,
    touch: &mut dyn FnMut(&'static str),
) -> Result<Option<(Declared, CommandWrites)>, EntryRefusal> {
    if !selected() {
        return Ok(None);
    }
    if !uses_write_sandbox
        || matches!(config.action, Action::Workflow(..))
        || config.field_sources.run_budget.is_some()
    {
        return Ok(None);
    }
    // Empty, or not text: refused here, never taken for off.
    let id = std::env::var(RUN_BUDGET_ENV)
        .ok()
        .filter(|id| valid_budget_id(id))
        .ok_or(EntryRefusal::InvalidBudgetId)?;
    refuse_a_key_commands_inherit(config)?;
    let writes = writes().ok_or(EntryRefusal::NoSandboxPolicy)?;
    let policy = read_policy(&id, &writes, touch)?;
    Ok(Some((policy, writes)))
}

/// The entry a run asks its wallet for.
fn entry_of(config: &Config) -> LedgerEntry {
    if config.resume.is_some() && !config.fresh_session {
        LedgerEntry::Resume
    } else {
        LedgerEntry::Fresh
    }
}

/// What [`open_for_run`] would decide, with nothing opened, made, locked, or saved (Issue #1013).
/// `writes` is where commands of the run would write, from a diagnosis of the sandbox the run
/// would install. Every judgement is the run's own: the same selection, ID, key, place, and
/// decode, then the same way to the wallet's directory, and the ledger already there, if any, held
/// to the declaration by the same continuation. That ledger is read without the lock, which only
/// an open takes, so [`UnlockedLedger`] says so.
pub(crate) fn check_without_opening(
    uses_write_sandbox: bool,
    config: &Config,
    writes: Option<CommandWrites>,
) -> Result<Option<WalletCheck>, EntryRefusal> {
    let Some((policy, writes)) =
        declared_for_run(uses_write_sandbox, config, || writes, &mut |_| {})?
    else {
        return Ok(None);
    };
    let entry = entry_of(config);
    let explicit_profile = config.profile_explicit.then_some(config.profile.as_str());
    let (budget_id, basis, ledger) = match &policy {
        Declared::V1(policy) => (
            policy.budget_id.clone(),
            super::responses::AccountingBasis::ProviderBilled,
            super::ledger::judge_unlocked_v1(
                policy,
                &config.workspace_root,
                explicit_profile,
                &writes,
            ),
        ),
        Declared::V2(policy) => (
            policy.budget_id.clone(),
            super::responses::AccountingBasis::UsageTariff,
            super::ledger_v2::judge_unlocked(
                policy,
                &config.workspace_root,
                explicit_profile,
                &writes,
            ),
        ),
    };
    let ledger = ledger.map_err(EntryRefusal::Wallet)?;
    if entry == LedgerEntry::Resume && ledger == UnlockedLedger::Absent {
        return Err(EntryRefusal::Wallet(LedgerRefusal::Missing));
    }
    Ok(Some(WalletCheck {
        budget_id,
        basis,
        entry,
        ledger,
    }))
}

/// A wallet as [`check_without_opening`] found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WalletCheck {
    pub(crate) budget_id: String,
    pub(crate) basis: super::responses::AccountingBasis,
    pub(crate) entry: LedgerEntry,
    pub(crate) ledger: UnlockedLedger,
}

pub(crate) use super::ledger::UnlockedLedger;

/// A declaration of either protocol. Which one is read off its `protocol`; any file that does not
/// name v2 is decoded as v1, exactly as before v2 existed.
enum Declared {
    V1(RunBudgetPolicy),
    V2(RunBudgetPolicyV2),
}

fn decode_declared(bytes: &[u8], id: &str) -> Result<Declared, EntryRefusal> {
    if names_protocol_v2(bytes) {
        return RunBudgetPolicyV2::decode(bytes, id)
            .map(Declared::V2)
            .map_err(EntryRefusal::PolicyV2);
    }
    RunBudgetPolicy::decode(bytes, id)
        .map(Declared::V1)
        .map_err(EntryRefusal::Policy)
}

/// The operator's declaration of `id`, read with a bound through a walk that follows no link below
/// the root, from a place no command of the run can write.
fn read_policy(
    id: &str,
    writes: &CommandWrites,
    touch: &mut dyn FnMut(&'static str),
) -> Result<Declared, EntryRefusal> {
    touch("root");
    let root = crate::planner::artifact_contract_checks::config_root_from_environment()
        .filter(|root| root.is_absolute())
        .ok_or(EntryRefusal::NoOperatorRoot)?;
    let root = std::fs::canonicalize(root).map_err(|_| EntryRefusal::NoOperatorRoot)?;
    let relative = Path::new(POLICY_DIRECTORY).join(format!("{id}.json"));
    if within_command_reach(&root.join(&relative), writes) {
        return Err(EntryRefusal::PolicyInCommandReach);
    }
    touch("policy");
    let file = crate::tools::dir_fd::open_read_file(&root, &relative)
        .map_err(|_| EntryRefusal::PolicyUnreadable)?;
    let mut bytes = Vec::new();
    file.take(MOST_POLICY_BYTES_READ)
        .read_to_end(&mut bytes)
        .map_err(|_| EntryRefusal::PolicyUnreadable)?;
    decode_declared(&bytes, id)
}

/// Whether `path` is under the workspace, the run's temporary, or a cache the sandbox lets its
/// commands write, each as it really leads.
fn within_command_reach(path: &Path, writes: &CommandWrites) -> bool {
    let policy = writes.policy();
    let caches = &policy.caches;
    let roots: Vec<&PathBuf> = [&policy.workspace_root, &policy.run_tmp_dir]
        .into_iter()
        .chain(
            [
                &caches.cargo_registry,
                &caches.cargo_git,
                &caches.cargo_package_cache,
                &caches.npm,
                &caches.pip,
                &caches.playwright,
            ]
            .into_iter()
            .flatten(),
        )
        .collect();
    roots.into_iter().any(|root| {
        let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.clone());
        path.starts_with(root)
    })
}

/// Whether `name` may be the GUI's operator-pinned provider key variable. The same two rules
/// the CLI applies to a configured `api_key_env`: a control of the run budget is refused by
/// [`is_a_control`], and a variable a command inherits or is handed is refused by
/// [`refuse_a_key_commands_inherit`]. Only the name is compared; no value is read.
pub(crate) fn gui_key_env_name_refused(name: &str) -> bool {
    is_a_control(name) || commands_inherit(name) || commands_are_handed(name)
}

/// The provider key's variable may not be one a Bash command of the run inherits from this
/// process, nor one this program hands a command itself.
fn refuse_a_key_commands_inherit(config: &Config) -> Result<(), EntryRefusal> {
    let key = config
        .openai_compatible
        .as_ref()
        .and_then(|compatible| compatible.api_key_env.as_deref());
    match key {
        Some(name) if commands_inherit(name) || commands_are_handed(name) => {
            Err(EntryRefusal::KeyReachesCommands)
        }
        _ => Ok(()),
    }
}

/// What `bounded_process` passes from this process's environment to every child it spawns, as it
/// is written there. This is a copy, since the list there is private and `bounded_process` is not
/// this module's to change. A test holds the two together: it reads every name and prefix written
/// in `child_env_allowed`, with the near misses beside each (another case, the legacy spelling,
/// one character more, a prefix's own edge), runs a real child with each, and requires every name
/// a child gets to be one refused here. What it cannot see is a rule that is not written as a
/// string in that function.
pub(crate) fn commands_inherit(name: &str) -> bool {
    matches!(
        name,
        "PATH" | "HOME" | "LANG" | "TERM" | "RUSTUP_HOME" | "CARGO_HOME"
    ) || name.starts_with("LC_")
        || name.starts_with("npm_config_")
}

/// What `bounded_process` lets a caller set on a child, beside what it inherits. A key under one of
/// these names could be handed on by whoever sets it.
fn commands_are_handed(name: &str) -> bool {
    matches!(
        name,
        "NODE_ENV"
            | "NODE_OPTIONS"
            | "NODE_PATH"
            | "PLAYWRIGHT_BROWSERS_PATH"
            | "NEXT_TELEMETRY_DISABLED"
            | "PORT"
            | "TMPDIR"
    ) || [
        "COMMANDAGENT_FOREIGN_TOOLCHAIN_ROOT",
        "COMMANDAGENT_FOREIGN_TOOLCHAIN_EVENTS",
    ]
    .iter()
    .any(|current| crate::env_compat::matches_current_or_legacy(name, current))
}

#[cfg(test)]
#[path = "entry_tests.rs"]
mod tests;

/// Issue #1006: which decoder a declaration goes to.
#[cfg(test)]
mod declared_tests {
    use serde_json::json;

    use super::super::policy::PolicyRefusal;
    use super::super::policy_v2::PolicyV2Refusal;
    use super::super::policy_v2::test_support::{WALLET, policy_v2_value};
    use super::super::test_support::policy_value;
    use super::{Declared, EntryRefusal, decode_declared};

    #[test]
    fn a_declaration_goes_to_the_decoder_its_protocol_names() {
        let v2 = policy_v2_value().to_string();
        assert!(matches!(
            decode_declared(v2.as_bytes(), WALLET),
            Ok(Declared::V2(_))
        ));
        let mut v1 = policy_value();
        v1["budget_id"] = json!(WALLET);
        assert!(matches!(
            decode_declared(v1.to_string().as_bytes(), WALLET),
            Ok(Declared::V1(_))
        ));
        // A v2 file that is not right is refused by the v2 decoder, in its words.
        let mut bad = policy_v2_value();
        bad["extra"] = json!(0);
        assert!(matches!(
            decode_declared(bad.to_string().as_bytes(), WALLET),
            Err(EntryRefusal::PolicyV2(PolicyV2Refusal::Malformed))
        ));
        let mut bad = policy_v2_value();
        bad["accounting_basis"] = json!("provider_billed");
        assert!(matches!(
            decode_declared(bad.to_string().as_bytes(), WALLET),
            Err(EntryRefusal::PolicyV2(
                PolicyV2Refusal::WrongAccountingBasis
            ))
        ));
        // Anything that does not name v2 is v1's, as before: another protocol, no protocol, or
        // not JSON.
        let mut other = policy_value();
        other["protocol"] = json!("run-budget.policy/v3");
        assert!(matches!(
            decode_declared(other.to_string().as_bytes(), "wallet-alpha"),
            Err(EntryRefusal::Policy(PolicyRefusal::WrongProtocol))
        ));
        assert!(matches!(
            decode_declared(b"not json", WALLET),
            Err(EntryRefusal::Policy(PolicyRefusal::Malformed))
        ));
        let huge = vec![b' '; (1 << 20) + 1];
        assert!(matches!(
            decode_declared(&huge, WALLET),
            Err(EntryRefusal::Policy(PolicyRefusal::TooLarge))
        ));
    }
}
