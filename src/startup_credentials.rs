//! Keep provider credentials out of this process's exec-time environment (Issue #974).
//!
//! On macOS, any process of the same user can read another's exec-time environment and argv
//! through `KERN_PROCARGS2`. That area is fixed by the exec: removing a variable later changes
//! nothing in it. So the host's first act, when a protected credential is in its environment,
//! is to exec itself without that credential and hand the value over a pipe.
//!
//! - Step 0, first in `main`: write the values to a pipe that takes them without blocking, then
//!   exec the same binary with the same argv, without those variables, with the pipe's number
//!   in [`BOOT_FD_ENV`], and, when it took a control of the run budget out, one fixed word of
//!   this source in [`TAKEN_OUT_ENV`]. Nothing else it writes there comes from a name, a
//!   config, or an expansion, any of which can be a credential's value.
//! - Step 1, the same pid after that exec: read the pipe within a bound, close it, and keep the
//!   values in a read-only store in this process. They are not put back into the environment,
//!   so no child can inherit them by accident. Whether a control was taken out is kept once
//!   beside them, and neither marker stays in the environment.
//!
//! The marker is not proof of anything. It names an input from outside this process, judged
//! like one, and a marker beside a credential that is still in the environment is refused.
//!
//! A library caller and every operating system other than macOS and Linux never reach this:
//! [`var`] is then the plain environment read it always was. A failure stops the start. Nothing
//! here continues with a credential still in the exec-time environment.
//!
//! Linux takes the same start. Before it, each image of the process marks itself as not
//! dumpable, and goes on with one warning line if the kernel refuses. An exec resets the mark,
//! so every image makes it first, and a child this process starts has it only until its exec.
//! Starting again there needs `/proc`, and a process the system started from this program's own
//! file; where either is missing, a start with a credential stops. So does one from a path with
//! a backslash or a newline in it.
//!
//! Limits on Linux: the mark does not hold off a reader that has `CAP_SYS_PTRACE`, as root in a
//! privileged container does, and what the launching process keeps in its own environment is
//! outside this program.

use std::collections::BTreeMap;
use std::env::VarError;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::sync::OnceLock;

use crate::config::credentials_store::{self, StoreState};
use crate::sensitive_data::{
    CollectionRefusal, MIN_GENERIC_SECRET_LEN, TerminalBaseSnapshot, install_terminal_base,
    install_terminal_extra_values,
};

/// Command-line flag naming the CLI's compatible provider key environment variable.
pub const CLI_API_KEY_ENV_FLAG: &str = "--api-key-env";
/// Command-line flag naming the GUI server's compatible provider key environment variable.
pub const GUI_API_KEY_ENV_FLAG: &str = "--openai-compatible-api-key-env";

/// The provider keys a run always treats as credentials, selected or not.
pub const BUILT_IN_CREDENTIAL_NAMES: [&str; 5] = [
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "LM_STUDIO_API_TOKEN",
    "JEV_API_KEY",
    "ANTHROPIC_API_KEY",
];

/// The read-only store. It says how many values it holds and nothing about them.
struct Held(BTreeMap<String, String>);

impl fmt::Debug for Held {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Held")
            .field("count", &self.0.len())
            .finish_non_exhaustive()
    }
}

static HELD: OnceLock<Held> = OnceLock::new();

fn held(name: &str) -> Option<&'static str> {
    HELD.get()?.0.get(name).map(String::as_str)
}

/// Set once, by step 1, when step 0's word says it took a control of the run budget out.
static TOOK_A_CONTROL: OnceLock<()> = OnceLock::new();

/// Whether this process's start took a control of the run budget out of the environment, as
/// the start itself said when it took it. `false` when it said nothing: it took none, it took
/// nothing out, on every other operating system, and for a library caller.
pub(crate) fn the_start_took_a_control() -> bool {
    TOOK_A_CONTROL.get().is_some()
}

/// A credential by name: what step 1 received, then the process environment. This is the only
/// way to read a received value by name. The caller uses it for its own request and must not
/// copy it to a child's environment or arguments.
pub fn var(name: &str) -> Result<String, VarError> {
    match held(name) {
        Some(value) => Ok(value.to_string()),
        None => std::env::var(name),
    }
}

/// Whether a received credential is present and not blank. Never returns the value.
pub fn is_present(name: &str) -> bool {
    match held(name) {
        Some(value) => !value.trim().is_empty(),
        None => std::env::var_os(name)
            .is_some_and(|value| value.to_str().is_some_and(|text| !text.trim().is_empty())),
    }
}

/// Whether the value received for `name` can be registered by the GUI's secret catalog.
/// A short, reserved, or fixed-identifier value is refused without returning it.
pub fn is_registrable_secret(name: &str) -> bool {
    let Ok(value) = var(name) else {
        return false;
    };
    let mut catalog = crate::sensitive_data::SecretCatalog::new();
    catalog
        .register_credential("configured provider key", &value)
        .is_ok()
}

/// Whether `name` can itself be registered by the GUI's secret catalog as a redacted value.
pub fn is_registrable_name(name: &str) -> bool {
    let mut catalog = crate::sensitive_data::SecretCatalog::new();
    catalog
        .register_credential("configured key variable name", name)
        .is_ok()
}

/// Whether the received value for `name` occurs in `text`. Never returns the value.
pub fn value_occurs_in(name: &str, text: &str) -> bool {
    var(name)
        .ok()
        .map(|value| {
            let value = value.trim();
            !value.is_empty() && text.contains(value)
        })
        .unwrap_or(false)
}

/// The value of the variable named by the GUI's operator-pinned openai-compatible
/// configuration, for the one delegated child that needs it. A received value is read
/// from the start-up store; otherwise the plain environment read is returned.
pub fn delegation_env_value(name: &str) -> Option<std::ffi::OsString> {
    var_os(name)
}

/// Whether `name` is refused as the GUI's operator-pinned openai-compatible key variable
/// by the CLI's two existing key-variable rules.
pub fn gui_key_env_name_refused(name: &str) -> bool {
    crate::structured_budget::entry::gui_key_env_name_refused(name)
}

/// The same for the GUI's delegation, the one place a received value goes to a child's
/// environment: that child's own start removes it again. With nothing received, this is the
/// plain environment read it was.
pub fn var_os(name: &str) -> Option<std::ffi::OsString> {
    match held(name) {
        Some(value) => Some(value.into()),
        None => std::env::var_os(name),
    }
}

/// Every received value, for what must recognize or scrub one. Empty when step 1 did not run.
pub(crate) fn held_values() -> Vec<&'static str> {
    HELD.get()
        .map(|held| held.0.values().map(String::as_str).collect())
        .unwrap_or_default()
}

/// Build the process terminal-redaction base before arguments are parsed.
pub fn init_terminal_redaction_base(flag: &str) {
    install_terminal_base(terminal_base_snapshot(flag, std::env::args_os()));
}

/// Add the compatible provider key variable named after argument parsing.
pub fn record_terminal_redaction_key_env(name: Option<&str>) {
    let mut values = Vec::new();
    if let Some(name) = name.map(str::trim).filter(|name| is_key_env_name(name))
        && let Ok(value) = var(name)
    {
        push_terminal_value(&mut values, &value);
    }
    install_terminal_extra_values(values);
}

fn terminal_base_snapshot<I>(flag: &str, arguments: I) -> TerminalBaseSnapshot
where
    I: IntoIterator,
    I::Item: AsRef<OsStr>,
{
    let mut values = Vec::new();
    for value in held_values() {
        push_terminal_value(&mut values, value);
    }
    for name in BUILT_IN_CREDENTIAL_NAMES {
        if let Ok(value) = var(name) {
            push_terminal_value(&mut values, &value);
        }
    }
    for name in argument_key_env_names(arguments, flag) {
        if let Ok(value) = var(&name) {
            push_terminal_value(&mut values, &value);
        }
    }
    let mut failure_reason: Option<Option<String>> = None;
    match credentials_store::snapshot() {
        StoreState::Loaded(store) => {
            for (_, value) in store.pairs() {
                push_terminal_value(&mut values, value);
            }
        }
        StoreState::Absent | StoreState::Ignored(_) => {}
        StoreState::Refused(refusal) => {
            failure_reason = Some(terminal_refusal_reason(refusal));
        }
    }
    match failure_reason {
        Some(reason) => TerminalBaseSnapshot::Failed { values, reason },
        None => TerminalBaseSnapshot::Ready(values),
    }
}

fn terminal_refusal_reason(refusal: &CollectionRefusal) -> Option<String> {
    match refusal {
        CollectionRefusal::Read { .. } | CollectionRefusal::FileTooLarge { .. } => {
            Some(refusal.to_string())
        }
        CollectionRefusal::TooManyFiles { .. }
        | CollectionRefusal::TooManyValues { .. }
        | CollectionRefusal::CredentialTooShort { .. }
        | CollectionRefusal::ReservedValue { .. } => None,
    }
}

fn push_terminal_value(values: &mut Vec<String>, value: &str) {
    let trimmed = value.trim();
    if trimmed.chars().count() >= MIN_GENERIC_SECRET_LEN {
        values.push(trimmed.to_string());
    }
}

fn is_key_env_name(name: &str) -> bool {
    let mut characters = name.chars();
    characters
        .next()
        .is_some_and(|first| first == '_' || first.is_ascii_alphabetic())
        && characters.all(|character| character == '_' || character.is_ascii_alphanumeric())
}

fn argument_key_env_names<I>(arguments: I, flag: &str) -> Vec<String>
where
    I: IntoIterator,
    I::Item: AsRef<OsStr>,
{
    let arguments: Vec<OsString> = arguments
        .into_iter()
        .map(|argument| argument.as_ref().to_os_string())
        .collect();
    let mut names = Vec::new();
    let mut index = 0usize;
    while index < arguments.len() {
        let argument = &arguments[index];
        if argument.as_os_str() == OsStr::new("--") {
            break;
        }
        let Some(text) = argument.to_str() else {
            index += 1;
            continue;
        };
        if text == flag
            && let Some(name) = arguments
                .get(index + 1)
                .and_then(|next| next.to_str())
                .map(|name| name.trim())
            && is_key_env_name(name)
        {
            names.push(name.to_string());
        } else if let Some(name) = text
            .strip_prefix(flag)
            .and_then(|rest| rest.strip_prefix('='))
            .map(|name| name.trim())
            && is_key_env_name(name)
        {
            names.push(name.to_string());
        }
        index += 1;
    }
    names
}

/// Step 0 or 1 for the command-line binary. Call this first in `main`, while one thread runs.
pub fn bootstrap_cli() {
    #[cfg(target_os = "linux")]
    start_flag::apply();
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    boot::run(cli_api_key_env);
}

/// The same for the GUI server, which has no provider arguments. Call this before its async
/// runtime starts. The operator-pinned openai-compatible key variable named by the startup
/// arguments is included in the handoff.
pub fn bootstrap_gui() {
    #[cfg(target_os = "linux")]
    start_flag::apply();
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    boot::run(gui_api_key_env);
}

#[cfg(target_os = "linux")]
mod start_flag {
    use std::io::Write as _;

    pub(super) fn apply() {
        let off: libc::c_ulong = 0;
        // SAFETY: this option sets one flag of this process and takes no pointer.
        let answer = unsafe { libc::prctl(libc::PR_SET_DUMPABLE, off, off, off, off) };
        if let Some(line) = warning(answer, std::io::Error::last_os_error) {
            let _ = writeln!(std::io::stderr(), "{line}");
        }
    }

    /// What to say when the call did not answer 0: the system's reason, and nothing of this
    /// process. The start goes on.
    pub(super) fn warning(answer: i32, reason: impl FnOnce() -> std::io::Error) -> Option<String> {
        (answer != 0).then(|| {
            format!(
                "warning: a startup process setting was not applied: {}",
                reason()
            )
        })
    }
}

/// The openai-compatible key variable named on the GUI server's own command line. A value
/// that does not parse ends the start right after this with no server started, so it adds
/// no name.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn gui_api_key_env() -> Option<String> {
    let mut arguments = std::env::args_os().skip(1);
    let mut name = None;
    while let Some(argument) = arguments.next() {
        let Ok(text) = argument.into_string() else {
            return None;
        };
        if let Some(value) = text.strip_prefix("--openai-compatible-api-key-env=") {
            let value = value.trim();
            name = frame::is_name(value).then(|| value.to_string());
        } else if text == "--openai-compatible-api-key-env" {
            name = arguments
                .next()
                .and_then(|value| value.into_string().ok())
                .map(|value| value.trim().to_string())
                .filter(|value| frame::is_name(value));
        }
    }
    name
}

/// The compatible provider's key name, by the same resolution a run uses. A command line that
/// does not parse ends the process right after this with no tool started, so it adds no name.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn cli_api_key_env() -> Option<String> {
    let parsed = crate::provider_cli::parse_from(std::env::args_os()).ok()?;
    let root = parsed
        .cli
        .cwd
        .clone()
        .or_else(|| std::env::current_dir().ok())
        .and_then(|root| root.canonicalize().ok());
    match parsed.provider_options.api_key_env {
        Some(name) => frame::is_name(name.trim()).then(|| name.trim().to_string()),
        None => crate::config::preset_api_key_env(
            &root?,
            parsed.cli.preset.as_deref(),
            parsed.cli.no_preset,
        ),
    }
}

/// The bytes on the pipe. Every length is checked against what is left, so nothing is read past
/// the end and no sum can overflow.
#[cfg(any(target_os = "macos", target_os = "linux", test))]
mod frame {
    use std::collections::BTreeMap;

    const MAGIC: &[u8] = b"CACRED1\n";
    /// Everything on the pipe: the header, the count, each length, each name, each value.
    pub(super) const MAX_BYTES: usize = 16 * 1024;

    pub(super) fn is_name(name: &str) -> bool {
        let mut characters = name.chars();
        characters
            .next()
            .is_some_and(|first| first == '_' || first.is_ascii_alphabetic())
            && characters.all(|character| character == '_' || character.is_ascii_alphanumeric())
    }

    pub(super) fn encode(pairs: &[(String, String)]) -> Option<Vec<u8>> {
        let mut bytes = MAGIC.to_vec();
        bytes.extend_from_slice(&u32::try_from(pairs.len()).ok()?.to_be_bytes());
        for (name, value) in pairs {
            for part in [name, value] {
                bytes.extend_from_slice(&u32::try_from(part.len()).ok()?.to_be_bytes());
                bytes.extend_from_slice(part.as_bytes());
            }
            if bytes.len() > MAX_BYTES {
                return None;
            }
        }
        Some(bytes)
    }

    fn take<'a>(bytes: &mut &'a [u8], length: usize) -> Option<&'a [u8]> {
        if bytes.len() < length {
            return None;
        }
        let (head, tail) = bytes.split_at(length);
        *bytes = tail;
        Some(head)
    }

    fn take_length(bytes: &mut &[u8]) -> Option<usize> {
        let raw: [u8; 4] = take(bytes, 4)?.try_into().ok()?;
        usize::try_from(u32::from_be_bytes(raw)).ok()
    }

    fn take_text(bytes: &mut &[u8]) -> Option<String> {
        let length = take_length(bytes)?;
        let text = std::str::from_utf8(take(bytes, length)?).ok()?;
        (!text.is_empty() && !text.contains('\0')).then(|| text.to_string())
    }

    /// `None` for anything but exactly what [`encode`] writes, within the bound, with one value
    /// for each well-formed name.
    pub(super) fn decode(mut bytes: &[u8]) -> Option<BTreeMap<String, String>> {
        if bytes.len() > MAX_BYTES || take(&mut bytes, MAGIC.len())? != MAGIC {
            return None;
        }
        let count = take_length(&mut bytes)?;
        let mut pairs = BTreeMap::new();
        for _ in 0..count {
            let name = take_text(&mut bytes)?;
            let value = take_text(&mut bytes)?;
            if !is_name(&name) || pairs.insert(name, value).is_some() {
                return None;
            }
        }
        bytes.is_empty().then_some(pairs)
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod boot {
    use std::collections::BTreeSet;
    use std::ffi::{OsStr, OsString};
    use std::io::Write as _;
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::process::CommandExt as _;
    #[cfg(any(target_os = "linux", test))]
    use std::path::Path;
    use std::path::PathBuf;

    use super::{Held, frame};

    /// Names an input from outside this process. It does not match the credential predicate.
    const BOOT_FD_ENV: &str = "COMMANDAGENT_BOOT_FD";
    /// Says that step 0 took a control of the run budget out of the environment. An input from
    /// outside like the other, and no credential name either. Its value is [`THE_WORD`] and
    /// nothing else.
    const TAKEN_OUT_ENV: &str = "COMMANDAGENT_BOOT_TAKEN_OUT";
    /// The one value step 0 writes in [`TAKEN_OUT_ENV`], fixed here: no name, config, or
    /// expansion is ever written in its place.
    const THE_WORD: &str = "a-control-of-the-run-budget";

    /// A fixed reason, and never a name's value: this ends the start.
    fn stop(reason: &str) -> ! {
        let _ = writeln!(
            std::io::stderr(),
            "error: the startup credential handoff failed: {reason}"
        );
        std::process::exit(1)
    }

    pub(super) fn run(extra_name: fn() -> Option<String>) {
        match std::env::var_os(BOOT_FD_ENV) {
            Some(marker) => receive(&marker, extra_name),
            None => hand_off(extra_name),
        }
    }

    fn protected_names(extra_name: fn() -> Option<String>) -> BTreeSet<String> {
        super::BUILT_IN_CREDENTIAL_NAMES
            .iter()
            .map(ToString::to_string)
            .chain(extra_name())
            .collect()
    }

    fn present(name: &str) -> Option<OsString> {
        std::env::var_os(name).filter(|value| !value.is_empty())
    }

    /// Step 0. A value that is not text was never readable as a credential, so it stays
    /// unreadable: it leaves the environment and does not travel. A marker this process was
    /// given is no word of this start's: it leaves the environment first, exec or not, and only
    /// this start's own judgement writes one again.
    fn hand_off(extra_name: fn() -> Option<String>) {
        // SAFETY: this is the first act of `main`, while one thread runs.
        unsafe { std::env::remove_var(TAKEN_OUT_ENV) };
        let names = protected_names(extra_name);
        let found = names
            .iter()
            .filter_map(|name| Some((name.clone(), present(name)?)))
            .collect::<Vec<_>>();
        if found.is_empty() {
            return;
        }
        let pairs = found
            .into_iter()
            .filter_map(|(name, value)| Some((name, value.into_string().ok()?)))
            .collect::<Vec<_>>();
        let Some(bytes) = frame::encode(&pairs) else {
            stop("the credentials exceed the bound");
        };
        let reader = write_to_pipe(&bytes);
        exec_self(&names, reader);
    }

    /// The reader, inheritable, at 3 or above. Nothing reads until after the exec, so a write
    /// that would wait can never finish: the writer does not block, and any shortfall stops.
    fn write_to_pipe(bytes: &[u8]) -> i32 {
        let reader = fill_pipe(bytes).unwrap_or_else(|reason| stop(reason));
        if reader > 2 {
            return reader;
        }
        // A caller that closed a standard stream gave the pipe its number. Those are not used
        // for this, so the reader moves up.
        // SAFETY: `reader` is open, and this makes a new descriptor at 3 or above.
        let moved = unsafe { libc::fcntl(reader, libc::F_DUPFD, 3) };
        if moved < 0 {
            stop("the pipe could not be moved");
        }
        // SAFETY: this closes the old number of the reader, once.
        unsafe { libc::close(reader) };
        moved
    }

    /// A new pipe holding `bytes` with its writer closed, or why not. A refusal ends the start,
    /// which is what closes the two ends then.
    fn fill_pipe(bytes: &[u8]) -> Result<i32, &'static str> {
        let mut ends = [-1i32; 2];
        // SAFETY: `ends` is writable for the two descriptors `pipe` returns.
        if unsafe { libc::pipe(ends.as_mut_ptr()) } != 0 {
            return Err("a pipe could not be made");
        }
        let [reader, writer] = ends;
        set_flag(writer, libc::F_SETFD, libc::FD_CLOEXEC);
        set_flag(writer, libc::F_SETFL, libc::O_NONBLOCK);
        let mut written = 0;
        while written < bytes.len() {
            let pending = &bytes[written..];
            // SAFETY: `pending` is readable for this many bytes, and `writer` is open.
            let answer = unsafe { libc::write(writer, pending.as_ptr().cast(), pending.len()) };
            match usize::try_from(answer) {
                Ok(count) if count > 0 => written += count,
                _ if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted => {}
                _ => return Err("the pipe did not take the whole handoff"),
            }
        }
        // SAFETY: this closes the writer this function made, once.
        unsafe { libc::close(writer) };
        Ok(reader)
    }

    fn set_flag(descriptor: i32, command: i32, flag: i32) {
        // SAFETY: this sets one flag on a descriptor, and takes no pointer.
        if unsafe { libc::fcntl(descriptor, command, flag) } != 0 {
            stop("a pipe flag could not be set");
        }
    }

    /// The same binary, argv, working directory, and streams, and the same pid. This returns
    /// only by not returning.
    fn exec_self(names: &BTreeSet<String>, reader: i32) -> ! {
        let executable = own_executable().unwrap_or_else(|reason| stop(reason));
        let mut arguments = std::env::args_os();
        let first = arguments.next();
        let mut command = std::process::Command::new(&executable);
        if let Some(first) = first {
            command.arg0(first);
        }
        command.args(arguments).env_clear();
        for (name, value) in std::env::vars_os() {
            if !names.iter().any(|protected| OsStr::new(protected) == name) {
                command.env(name, value);
            }
        }
        command.env(BOOT_FD_ENV, reader.to_string());
        if names
            .iter()
            .any(|name| crate::structured_budget::entry::is_a_control(name))
        {
            command.env(TAKEN_OUT_ENV, THE_WORD);
        }
        set_flag(reader, libc::F_SETFD, 0);
        // Last before the exec, so as little as possible can change between the two.
        #[cfg(target_os = "linux")]
        if !leads_to_the_same_file(&executable, Path::new("/proc/self/exe")) {
            stop(
                "this executable's path does not lead to the started file; on Linux this needs /proc",
            );
        }
        let _failure = command.exec();
        stop("this executable could not be started again")
    }

    /// The path that starts this program again, or why there is none.
    #[cfg(not(target_os = "linux"))]
    fn own_executable() -> Result<PathBuf, &'static str> {
        std::env::current_exe().map_err(|_| "this executable could not be found")
    }

    /// The same on Linux, where the system answers with the file it started. That answer is
    /// used only when this code runs from that file, and the file is still there.
    #[cfg(target_os = "linux")]
    fn own_executable() -> Result<PathBuf, &'static str> {
        const NEEDS_PROC: &str = "this executable could not be found; Linux needs /proc for this";
        let path = std::env::current_exe().map_err(|_| NEEDS_PROC)?;
        let file = path.as_os_str().as_bytes();
        if file.ends_with(b" (deleted)") {
            return Err("this executable could not be found");
        }
        let areas = std::fs::read("/proc/self/maps").map_err(|_| NEEDS_PROC)?;
        let here = own_executable as *const () as usize;
        is_this_program(&areas, here, file)?;
        Ok(path)
    }

    /// Whether `areas` says the code at `address` is of `file`, or why this start ends.
    #[cfg(any(target_os = "linux", test))]
    pub(super) fn is_this_program(
        areas: &[u8],
        address: usize,
        file: &[u8],
    ) -> Result<(), &'static str> {
        // The list is not sure to write these two as a name has them.
        if file.iter().any(|byte| matches!(byte, b'\\' | b'\n')) {
            return Err(
                "this executable's path has a backslash or a newline; on Linux, use one without",
            );
        }
        if !area_is_of(areas, address, file) {
            return Err("the started file is not this program; on Linux, start it directly");
        }
        Ok(())
    }

    /// Whether `path` and `started` are one file, by the device and inode the same call gives for
    /// each. What cannot be read is not. The call is `stat` itself: where the program runs through
    /// a translator, the standard library's own call does not answer for the started program.
    #[cfg(any(target_os = "linux", test))]
    pub(super) fn leads_to_the_same_file(path: &Path, started: &Path) -> bool {
        let file = |path: &Path| {
            let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
            let mut found = std::mem::MaybeUninit::<libc::stat>::uninit();
            // SAFETY: `path` ends in a NUL, and `found` is writable for one `stat`.
            if unsafe { libc::stat(path.as_ptr(), found.as_mut_ptr()) } != 0 {
                return None;
            }
            // SAFETY: a call that returned zero filled all of it.
            let found = unsafe { found.assume_init() };
            Some((found.st_dev, found.st_ino))
        };
        matches!((file(path), file(started)), (Some(one), Some(other)) if one == other)
    }

    /// Whether `areas`, Linux's list of a process's mapped areas, says the one holding `address`
    /// is of `file`. A list that does not say so, for any reason, says no.
    #[cfg(any(target_os = "linux", test))]
    pub(super) fn area_is_of(areas: &[u8], address: usize, file: &[u8]) -> bool {
        let holds = |range: &[u8]| {
            let (start, end) = std::str::from_utf8(range).ok()?.split_once('-')?;
            let start = usize::from_str_radix(start, 16).ok()?;
            let end = usize::from_str_radix(end, 16).ok()?;
            Some((start..end).contains(&address))
        };
        areas
            .split(|byte| *byte == b'\n')
            .find_map(|line| {
                // The range, four more fields, then the name, padded and with its own spaces.
                let mut fields = line.splitn(6, |byte| *byte == b' ');
                let range = fields.next()?;
                holds(range)?.then(|| fields.nth(4).map_or(&[][..], <[u8]>::trim_ascii_start))
            })
            .is_some_and(|name| !name.is_empty() && name == file)
    }

    /// `3` or above, in plain digits with no sign or leading zero.
    fn parse_descriptor(marker: &OsStr) -> Option<i32> {
        let text = std::str::from_utf8(marker.as_bytes()).ok()?;
        if text.is_empty()
            || text.starts_with('0')
            || !text.bytes().all(|byte| byte.is_ascii_digit())
        {
            return None;
        }
        text.parse().ok().filter(|descriptor| *descriptor > 2)
    }

    /// Step 1. It holds the values before it judges their names, because the names can depend
    /// on a config that refers to them, and every refusal ends the process right there. Whether
    /// step 0 took a control out is kept as step 0 said it, and not found again from a config
    /// that can have changed since: only its exact word says so, and any other value stops the
    /// start. A handoff with no marker, step 0's when it took none or one made by hand, keeps
    /// nothing.
    fn receive(marker: &OsStr, extra_name: fn() -> Option<String>) {
        let descriptor = parse_descriptor(marker);
        let taken_out = std::env::var_os(TAKEN_OUT_ENV);
        // SAFETY: this is the first act of `main`, while one thread runs.
        unsafe { std::env::remove_var(BOOT_FD_ENV) };
        // SAFETY: as above.
        unsafe { std::env::remove_var(TAKEN_OUT_ENV) };
        let Some(descriptor) = descriptor else {
            stop("the handoff descriptor is not valid");
        };
        let received = read_pipe(descriptor);
        let Some(pairs) = frame::decode(&received) else {
            stop("the handoff is not well formed");
        };
        let keys = pairs.keys().cloned().collect::<Vec<_>>();
        if super::HELD.set(Held(pairs)).is_err() {
            stop("the handoff arrived twice");
        }
        let names = protected_names(extra_name);
        if !keys.iter().all(|key| names.contains(key)) {
            stop("the handoff holds a name that is not a credential of this run");
        }
        if names.iter().any(|name| present(name).is_some()) {
            stop("a credential is still in the environment");
        }
        let Some(taken_out) = taken_out else {
            return;
        };
        if taken_out != OsStr::new(THE_WORD) {
            stop("the handoff's marker is not the start's word");
        }
        if super::TOOK_A_CONTROL.set(()).is_err() {
            stop("the handoff arrived twice");
        }
    }

    /// One bound, one pass: the writer finished before the exec, so what would have to wait is
    /// not the handoff.
    fn read_pipe(descriptor: i32) -> Vec<u8> {
        // SAFETY: an all-zero `stat` is a valid value of this plain struct.
        let mut status: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `status` is writable, and an unused number only returns an error.
        if unsafe { libc::fstat(descriptor, &raw mut status) } != 0 {
            stop("the handoff descriptor is not open");
        }
        set_flag(descriptor, libc::F_SETFD, libc::FD_CLOEXEC);
        let result = read_bounded(descriptor, status.st_mode);
        // SAFETY: this closes the descriptor named for this handoff, once, on every way out.
        unsafe { libc::close(descriptor) };
        result.unwrap_or_else(|reason| stop(reason))
    }

    fn read_bounded(descriptor: i32, mode: libc::mode_t) -> Result<Vec<u8>, &'static str> {
        if mode & libc::S_IFMT != libc::S_IFIFO {
            return Err("the handoff descriptor is not a pipe");
        }
        // SAFETY: this sets one flag on an open descriptor, and takes no pointer.
        if unsafe { libc::fcntl(descriptor, libc::F_SETFL, libc::O_NONBLOCK) } != 0 {
            return Err("the handoff descriptor cannot be read");
        }
        let mut received = vec![0u8; frame::MAX_BYTES + 1];
        let mut filled = 0;
        loop {
            let room = &mut received[filled..];
            if room.is_empty() {
                return Err("the handoff exceeds the bound");
            }
            // SAFETY: `room` is writable for this many bytes, and `descriptor` is open.
            let answer = unsafe { libc::read(descriptor, room.as_mut_ptr().cast(), room.len()) };
            match usize::try_from(answer) {
                Ok(0) => {
                    received.truncate(filled);
                    return Ok(received);
                }
                Ok(count) => filled += count,
                _ if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted => {}
                _ => return Err("the handoff did not end"),
            }
        }
    }

    #[cfg(test)]
    pub(super) fn parse_descriptor_for_test(marker: &str) -> Option<i32> {
        parse_descriptor(OsStr::new(marker))
    }

    #[cfg(test)]
    pub(super) fn fill_pipe_for_test(bytes: &[u8]) -> Result<i32, &'static str> {
        fill_pipe(bytes)
    }

    #[cfg(test)]
    pub(super) const BOOT_FD_ENV_FOR_TEST: &str = BOOT_FD_ENV;

    #[cfg(test)]
    pub(super) const TAKEN_OUT_ENV_FOR_TEST: &str = TAKEN_OUT_ENV;

    #[cfg(test)]
    pub(super) const THE_WORD_FOR_TEST: &str = THE_WORD;
}

/// For a test that runs in a process of its own: fills the store once, as step 1 would.
#[cfg(test)]
pub(crate) fn hold_for_test(pairs: BTreeMap<String, String>) {
    assert!(HELD.set(Held(pairs)).is_ok(), "the store is filled once");
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{Held, frame};

    const DUMMY: &str = "fake-startup-credential-974-not-a-real-key";
    const OWN_PROCESS: &str = "G3_STARTUP_CREDENTIAL_TEST_OWN_PROCESS";

    /// The store is filled once per process and the environment is the whole process's, so this
    /// runs in the same test binary started again for this test alone.
    fn in_own_process(test: &str, scenario: fn()) {
        if std::env::var_os(OWN_PROCESS).is_some() {
            scenario();
            return;
        }
        assert_passes(&mut own_process(test));
    }

    /// This test binary, to be started again for `test` alone, from a cleared environment.
    fn own_process(test: &str) -> std::process::Command {
        let (_, module) = module_path!().split_once("::").unwrap();
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", &format!("{module}::{test}"), "--nocapture"])
            .env_clear()
            .env(OWN_PROCESS, "1")
            .env("TMPDIR", std::env::temp_dir());
        command
    }

    fn assert_passes(command: &mut std::process::Command) {
        let output = command.output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    const NAMES: [&str; 6] = [
        "OPENAI_API_KEY",
        "GEMINI_API_KEY",
        "LM_STUDIO_API_TOKEN",
        "JEV_API_KEY",
        "ANTHROPIC_API_KEY",
        "DUMMY_GATEWAY_NAME",
    ];

    fn value_of(name: &str) -> String {
        format!("{DUMMY}-{name}")
    }

    /// What each reader resolves now. Values are compared and never shown.
    fn resolved(root: &std::path::Path) -> Vec<(String, Option<String>)> {
        use crate::minimal_loop::request_pattern::JevClassifier;
        let mut rows = Vec::new();
        for name in NAMES {
            rows.push((
                format!("load_api_key {name}"),
                crate::config::load_api_key(root, name).ok(),
            ));
            rows.push((
                format!("load_process_api_key {name}"),
                crate::config::load_process_api_key(name).ok(),
            ));
            rows.push((
                format!("expansion {name}"),
                crate::config::expand_env_references(&format!("${{{name}}}")).ok(),
            ));
            rows.push((
                format!("doctor {name}"),
                crate::doctor::process_credential(name),
            ));
        }
        rows.push((
            "lm studio".to_string(),
            crate::providers::lm_studio::process_api_token(),
        ));
        rows.push((
            "jev".to_string(),
            JevClassifier::from_env().map(|jev| jev.api_key_for_test().to_string()),
        ));
        rows
    }

    /// PM condition 2. Every reader, through the store and through the environment.
    #[test]
    fn each_reader_resolves_a_received_value_as_it_resolved_the_environment() {
        in_own_process(
            "each_reader_resolves_a_received_value_as_it_resolved_the_environment",
            || {
                let root = tempfile::tempdir().unwrap();
                for name in NAMES {
                    // SAFETY: this process runs this test alone, on one thread at this point.
                    unsafe { std::env::set_var(name, value_of(name)) };
                }
                let through_environment = resolved(root.path());
                for name in NAMES {
                    // SAFETY: as above.
                    unsafe { std::env::remove_var(name) };
                }
                assert!(
                    resolved(root.path())
                        .iter()
                        .all(|(_, value)| value.is_none())
                );
                super::hold_for_test(
                    NAMES
                        .iter()
                        .map(|name| (name.to_string(), value_of(name)))
                        .collect(),
                );
                let through_store = resolved(root.path());
                for (from_store, from_environment) in through_store.iter().zip(&through_environment)
                {
                    assert!(from_store.1.is_some(), "{} is unset", from_store.0);
                    assert!(from_store == from_environment, "{} differs", from_store.0);
                }
                let catalog = crate::config::build_secret_sources(root.path(), None).unwrap();
                for name in NAMES {
                    let value = value_of(name);
                    assert!(
                        catalog.values().contains(&value),
                        "{name} is not in the catalog"
                    );
                }
                assert_eq!(super::held_values().len(), NAMES.len());
            },
        );
    }

    /// The order: what was received, then the environment, and each reader's own dotenv rule.
    #[test]
    fn a_received_value_comes_first_and_a_reader_keeps_its_dotenv_rule() {
        in_own_process(
            "a_received_value_comes_first_and_a_reader_keeps_its_dotenv_rule",
            || {
                let root = tempfile::tempdir().unwrap();
                std::fs::write(
                    root.path().join(".env"),
                    format!("DOTENV_ONLY_NAME={DUMMY}-dotenv\nOPENAI_API_KEY={DUMMY}-dotenv\n"),
                )
                .unwrap();
                // SAFETY: this process runs this test alone, on one thread at this point.
                unsafe { std::env::set_var("ENVIRONMENT_ONLY_NAME", DUMMY) };
                // SAFETY: as above.
                unsafe { std::env::set_var("JEV_API_KEY", format!("{DUMMY}-environment")) };
                super::hold_for_test(BTreeMap::from([
                    ("OPENAI_API_KEY".to_string(), value_of("OPENAI_API_KEY")),
                    ("JEV_API_KEY".to_string(), value_of("JEV_API_KEY")),
                ]));
                let load = |name| crate::config::load_api_key(root.path(), name).ok();
                let process = |name| crate::config::load_process_api_key(name).ok();
                assert!(load("OPENAI_API_KEY") == Some(value_of("OPENAI_API_KEY")));
                assert!(process("JEV_API_KEY") == Some(value_of("JEV_API_KEY")));
                assert!(process("ENVIRONMENT_ONLY_NAME") == Some(DUMMY.to_string()));
                assert!(load("DOTENV_ONLY_NAME") == Some(format!("{DUMMY}-dotenv")));
                assert!(process("DOTENV_ONLY_NAME").is_none());
            },
        );
    }

    fn pairs(rows: &[(&str, &str)]) -> Vec<(String, String)> {
        rows.iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }

    fn encoded(rows: &[(&str, &str)]) -> Vec<u8> {
        frame::encode(&pairs(rows)).unwrap()
    }

    #[test]
    fn a_frame_round_trips_and_nothing_else_decodes() {
        let good = encoded(&[("OPENAI_API_KEY", DUMMY), ("AUTH", "another-dummy-value")]);
        let decoded = frame::decode(&good).unwrap();
        assert_eq!(decoded["OPENAI_API_KEY"], DUMMY);
        assert_eq!(decoded["AUTH"], "another-dummy-value");
        assert!(frame::decode(&encoded(&[])).unwrap().is_empty());

        let mut trailing = good.clone();
        trailing.push(0);
        let mut wrong_magic = good.clone();
        wrong_magic[0] ^= 1;
        let mut short_count = encoded(&[("A_NAME", "value")]);
        short_count[11] = 2;
        let mut long_count = encoded(&[]);
        long_count[8..12].copy_from_slice(&u32::MAX.to_be_bytes());
        let mut long_length = encoded(&[("A_NAME", "value")]);
        long_length[12..16].copy_from_slice(&u32::MAX.to_be_bytes());
        for (label, bad) in [
            ("empty", Vec::new()),
            ("truncated", good[..good.len() - 1].to_vec()),
            ("trailing", trailing),
            ("magic", wrong_magic),
            ("count", short_count),
            ("huge count", long_count),
            ("huge length", long_length),
            ("empty name", encoded(&[("", "value")])),
            ("bad name", encoded(&[("A-NAME", "value")])),
            ("digit first", encoded(&[("1NAME", "value")])),
            ("empty value", encoded(&[("A_NAME", "")])),
            ("NUL value", encoded(&[("A_NAME", "va\0lue")])),
            (
                "repeated",
                encoded(&[("A_NAME", "value"), ("A_NAME", "other")]),
            ),
        ] {
            assert_eq!(frame::decode(&bad), None, "{label}");
        }
        let mut not_text = encoded(&[("A_NAME", "value")]);
        let last = not_text.len() - 1;
        not_text[last] = 0xff;
        assert_eq!(frame::decode(&not_text), None);
    }

    #[test]
    fn the_bound_covers_the_whole_frame() {
        let value = "x".repeat(frame::MAX_BYTES);
        assert_eq!(frame::encode(&pairs(&[("A_NAME", &value)])), None);
        let fits = "x".repeat(frame::MAX_BYTES - 8 - 4 - 4 - 6 - 4);
        let at_bound = encoded(&[("A_NAME", &fits)]);
        assert_eq!(at_bound.len(), frame::MAX_BYTES);
        assert!(frame::decode(&at_bound).is_some());
        let mut over = at_bound;
        over.push(b'x');
        assert_eq!(frame::decode(&over), None);
    }

    #[test]
    fn the_store_never_shows_a_value() {
        let held = Held(BTreeMap::from([(
            "OPENAI_API_KEY".to_string(),
            DUMMY.to_string(),
        )]));
        let shown = format!("{held:?} {held:#?}");
        assert!(!shown.contains(DUMMY), "{shown}");
        assert!(!shown.contains("OPENAI_API_KEY"), "{shown}");
    }

    #[cfg(target_os = "linux")]
    fn process_setting() -> i32 {
        // SAFETY: this option reads one number of this process and takes no pointer.
        unsafe { libc::prctl(libc::PR_GET_DUMPABLE) }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_refused_process_setting_is_said_in_one_line() {
        use super::start_flag::warning;
        let reason = || std::io::Error::from_raw_os_error(libc::EPERM);
        assert_eq!(warning(0, reason), None);
        let line = warning(-1, reason).unwrap();
        assert!(line.starts_with("warning: "), "{line}");
        assert!(!line.contains('\n'), "{line}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_command_line_start_applies_the_process_setting() {
        in_own_process("the_command_line_start_applies_the_process_setting", || {
            assert_eq!(process_setting(), 1, "as a started program has it");
            super::bootstrap_cli();
            assert_eq!(process_setting(), 0);
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_server_start_applies_the_process_setting() {
        in_own_process("the_server_start_applies_the_process_setting", || {
            assert_eq!(process_setting(), 1, "as a started program has it");
            super::bootstrap_gui();
            assert_eq!(process_setting(), 0);
        });
    }

    /// What a start under test is given beside its credentials: each comes through as it was.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn kept_variables() -> [(&'static str, std::ffi::OsString); 4] {
        use std::os::unix::ffi::OsStringExt as _;
        [
            ("KEPT_PLAIN", "kept-value".into()),
            ("KEPT_EMPTY", "".into()),
            ("KEPT_SHAPE", "a=b=\n c ".into()),
            (
                "KEPT_BYTES",
                std::ffi::OsString::from_vec(vec![b'k', 0xff, 0xfe]),
            ),
        ]
    }

    /// One start of this test binary with a credential of each kind in its environment. The
    /// scenario's `start` does not return in the first image, so what follows it is judged in the
    /// image that stays. `arguments` are given after the harness's own.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn assert_the_start_holds(test: &str, start: fn(), arguments: &[&str], named: Option<&str>) {
        use std::os::unix::ffi::OsStringExt as _;
        use std::os::unix::process::CommandExt as _;
        const ARGV0: &str = "renamed-start";
        if std::env::var_os(OWN_PROCESS).is_none() {
            let mut command = own_process(test);
            command
                .arg0(ARGV0)
                .args(arguments)
                .envs(kept_variables())
                .env("OPENAI_API_KEY", DUMMY)
                .env("GEMINI_API_KEY", "")
                .env(
                    "JEV_API_KEY",
                    std::ffi::OsString::from_vec(vec![b'j', 0xff]),
                )
                .env("GATEWAY_KEY_NAME", DUMMY);
            assert_passes(&mut command);
            return;
        }
        let given = std::env::args_os().collect::<Vec<_>>();
        start();
        assert_eq!(std::env::args_os().collect::<Vec<_>>(), given);
        assert_eq!(given[0], ARGV0);
        for (name, value) in kept_variables() {
            assert_eq!(std::env::var_os(name), Some(value), "{name}");
        }
        for name in super::BUILT_IN_CREDENTIAL_NAMES {
            assert!(std::env::var_os(name).is_none(), "{name} is set");
        }
        assert!(super::var("OPENAI_API_KEY").as_deref() == Ok(DUMMY));
        assert!(super::is_present("OPENAI_API_KEY"));
        for name in ["GEMINI_API_KEY", "JEV_API_KEY"] {
            assert!(!super::is_present(name), "{name}");
        }
        assert!(super::var("GATEWAY_KEY_NAME").as_deref() == Ok(DUMMY));
        assert_eq!(
            std::env::var_os("GATEWAY_KEY_NAME").is_none(),
            named == Some("GATEWAY_KEY_NAME")
        );
        assert_eq!(super::held_values().len(), 1 + usize::from(named.is_some()));
        for marker in [
            super::boot::BOOT_FD_ENV_FOR_TEST,
            super::boot::TAKEN_OUT_ENV_FOR_TEST,
        ] {
            assert!(std::env::var_os(marker).is_none(), "{marker} is set");
        }
        #[cfg(target_os = "linux")]
        assert_the_image_is_marked_and_clean();
    }

    /// The mark is on, and what the system keeps of this image's start holds no built-in
    /// credential. That area is read with the mark lifted, in this test's own process only.
    #[cfg(target_os = "linux")]
    fn assert_the_image_is_marked_and_clean() {
        assert_eq!(process_setting(), 0);
        let on: libc::c_ulong = 1;
        let off: libc::c_ulong = 0;
        // SAFETY: this option sets one flag of this process and takes no pointer.
        let lifted = unsafe { libc::prctl(libc::PR_SET_DUMPABLE, on, off, off, off) };
        assert_eq!(lifted, 0);
        let area = std::fs::read("/proc/self/environ").unwrap();
        let area = String::from_utf8_lossy(&area);
        assert!(area.contains("KEPT_PLAIN=kept-value"), "the witness");
        for name in super::BUILT_IN_CREDENTIAL_NAMES {
            assert!(!area.contains(name), "{name}");
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn the_command_line_start_holds_what_it_received() {
        assert_the_start_holds(
            "the_command_line_start_holds_what_it_received",
            super::bootstrap_cli,
            &[],
            None,
        );
    }

    /// The name the server is given on its command line is taken too. The harness reads it as the
    /// text of a test to skip, which no test has.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn the_server_start_holds_what_it_received() {
        assert_the_start_holds(
            "the_server_start_holds_what_it_received",
            super::bootstrap_gui,
            &["--skip", "--openai-compatible-api-key-env=GATEWAY_KEY_NAME"],
            Some("GATEWAY_KEY_NAME"),
        );
    }

    /// The first image already has the mark when it does its part: this start ends inside that
    /// part, over the bound, and says at its exit what the mark was then.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_process_setting_comes_before_the_handoff() {
        const TEST: &str = "the_process_setting_comes_before_the_handoff";
        extern "C" fn say_the_setting() {
            let text: &[u8] = if process_setting() == 0 {
                b"setting-at-exit=0\n"
            } else {
                b"setting-at-exit=other\n"
            };
            // SAFETY: `text` is readable for its length, and standard error is open.
            unsafe { libc::write(2, text.as_ptr().cast(), text.len()) };
        }
        if std::env::var_os(OWN_PROCESS).is_some() {
            // SAFETY: the function takes nothing and returns nothing, and lives with the program.
            assert_eq!(unsafe { libc::atexit(say_the_setting) }, 0);
            super::bootstrap_cli();
            return;
        }
        let output = own_process(TEST)
            .env("OPENAI_API_KEY", "x".repeat(frame::MAX_BYTES))
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(
            stderr.contains("the credentials exceed the bound"),
            "{stderr}"
        );
        assert!(stderr.contains("setting-at-exit=0"), "{stderr}");
    }

    /// A name and the same bytes do not make one file.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn two_paths_are_one_file_only_by_device_and_inode() {
        use super::boot::leads_to_the_same_file as same;
        let directory = tempfile::tempdir().unwrap();
        let [one, twin, linked, pointed, missing] =
            ["one", "twin", "linked", "pointed", "missing"].map(|name| directory.path().join(name));
        std::fs::write(&one, "the same bytes").unwrap();
        std::fs::write(&twin, "the same bytes").unwrap();
        std::fs::hard_link(&one, &linked).unwrap();
        std::os::unix::fs::symlink(&one, &pointed).unwrap();
        for path in [&one, &linked, &pointed] {
            assert!(same(path, &one), "{path:?}");
        }
        assert!(!same(&twin, &one));
        assert!(!same(&missing, &one));
        assert!(!same(&one, &missing));
        assert!(!same(&missing, &missing));
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn the_file_of_an_area_is_the_one_the_systems_list_names() {
        use super::boot::area_is_of as of;
        const AREAS: &[u8] = b"00400000-00452000 r--p 00000000 08:02 17     /opt/app/program\n\
            00452000-00460000 r-xp 00052000 08:02 17                  /opt/app/program\n\
            7f0000000000-7f0000001000 r-xp 00000000 08:02 9 /opt/other dir/tool\n\
            7ffd00000000-7ffd00001000 rw-p 00000000 00:00 0 \n";
        let program: &[u8] = b"/opt/app/program";
        let tool: &[u8] = b"/opt/other dir/tool";
        assert!(of(AREAS, 0x452000, program));
        assert!(of(AREAS, 0x45ffff, program));
        assert!(of(AREAS, 0x7f00_0000_0000, tool));
        for (label, address, file) in [
            ("another file was started", 0x452000, tool),
            ("a name that only begins it", 0x452000, &program[..8]),
            ("the end of an area", 0x460000, program),
            ("no area", 0x10, program),
            ("an area of no file", 0x7ffd_0000_0000, &b""[..]),
        ] {
            assert!(!of(AREAS, address, file), "{label}");
        }
        assert!(!of(b"", 0x452000, program));
        assert!(!of(b"not a list\n", 0x452000, program));
    }

    /// Spaces and other scripts are taken as they are. Each case is listed as its path has it,
    /// so only the path can be what refuses one.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_path_is_matched_by_name_only_without_two_characters() {
        use super::boot::is_this_program as judge;
        const REFUSED: &str =
            "this executable's path has a backslash or a newline; on Linux, use one without";
        let area = |name: &str| format!("00400000-00452000 r-xp 00000000 08:02 17      {name}\n");
        for path in [
            "/opt/app/program",
            "/opt/two words/program",
            "/opt/道具 置き場/プログラム",
        ] {
            let listed = area(path);
            assert_eq!(
                judge(listed.as_bytes(), 0x400000, path.as_bytes()),
                Ok(()),
                "{path}"
            );
        }
        for path in ["/opt/a\\b/program", "/opt/a\nb/program"] {
            let listed = area(path);
            assert_eq!(
                judge(listed.as_bytes(), 0x400000, path.as_bytes()),
                Err(REFUSED),
                "{path:?}"
            );
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn the_marker_is_a_plain_number_above_the_standard_streams_and_no_credential_name() {
        use super::boot::{BOOT_FD_ENV_FOR_TEST, parse_descriptor_for_test as parse};
        assert!(!crate::sensitive_data::is_credential_name(
            BOOT_FD_ENV_FOR_TEST
        ));
        assert_eq!(parse("3"), Some(3));
        assert_eq!(parse("1024"), Some(1024));
        for bad in [
            "",
            "0",
            "1",
            "2",
            "-3",
            "+3",
            "03",
            " 3",
            "3 ",
            "3x",
            "x",
            "99999999999",
        ] {
            assert_eq!(parse(bad), None, "{bad:?}");
        }
    }

    /// The marker's name is no credential name, and its one value is a word of this source that
    /// is no name either: no variable can be named by it, so no value can stand in its place.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn the_marker_says_one_fixed_word_that_is_no_name() {
        use super::boot::{TAKEN_OUT_ENV_FOR_TEST, THE_WORD_FOR_TEST};
        assert!(!crate::sensitive_data::is_credential_name(
            TAKEN_OUT_ENV_FOR_TEST
        ));
        assert!(!frame::is_name(THE_WORD_FOR_TEST));
        assert!(!THE_WORD_FOR_TEST.is_empty());
    }

    /// A tool's child is started with the names its allowlist gives it, and the marker of the names
    /// taken out is none of them: from this process's environment or set on the command, it does
    /// not reach the child. `PATH`, on the same list, does: the child's environment was read.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_tool_child_does_not_inherit_the_names_taken_out() {
        const TEST: &str = "a_tool_child_does_not_inherit_the_names_taken_out";
        in_own_process(TEST, || {
            use super::boot::TAKEN_OUT_ENV_FOR_TEST as MARKER;
            // SAFETY: this process runs this test alone, on one thread at this point.
            unsafe { std::env::set_var(MARKER, "COMMANDAGENT_RUN_BUDGET") };
            // SAFETY: as above.
            unsafe { std::env::set_var("PATH", "/usr/bin:/bin") };
            let mut command = std::process::Command::new("/usr/bin/env");
            command
                .env(MARKER, "COMMANDAGENT_RUN_BUDGET")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null());
            let child = crate::bounded_process::spawn_child(&mut command).unwrap();
            let output = child.wait_with_output().unwrap();
            let shown = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success(), "{shown}");
            assert!(
                shown.lines().any(|line| line == "PATH=/usr/bin:/bin"),
                "{shown}"
            );
            assert!(!shown.contains(MARKER), "{shown}");
            assert!(!shown.contains("COMMANDAGENT_RUN_BUDGET"), "{shown}");
        });
    }

    /// Nothing reads this pipe until after the exec, so a write that waited would never end. It
    /// runs in a process of its own with a limit, because that wait is what this looks for, and
    /// it would otherwise be a wait in the test binary with both ends of a pipe open.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_pipe_that_is_full_ends_the_write_instead_of_making_it_wait() {
        use std::io::Read as _;
        use std::os::fd::FromRawFd as _;
        const TEST: &str = "a_pipe_that_is_full_ends_the_write_instead_of_making_it_wait";
        if std::env::var_os(OWN_PROCESS).is_some() {
            let over_any_pipe = vec![b'x'; 4 << 20];
            assert_eq!(
                super::boot::fill_pipe_for_test(&over_any_pipe),
                Err("the pipe did not take the whole handoff")
            );
            // The witness: what fits is all there, and the read ends because the writer closed.
            let reader = super::boot::fill_pipe_for_test(b"what fits").unwrap();
            // SAFETY: `reader` is open, and nothing else owns it.
            let mut reader = unsafe { std::fs::File::from_raw_fd(reader) };
            let mut heard = Vec::new();
            reader.read_to_end(&mut heard).unwrap();
            assert_eq!(heard, b"what fits");
            return;
        }
        let (_, module) = module_path!().split_once("::").unwrap();
        let log = tempfile::NamedTempFile::new().unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("{module}::{TEST}"), "--nocapture"])
            .env_clear()
            .env(OWN_PROCESS, "1")
            .env("TMPDIR", std::env::temp_dir())
            .stdin(std::process::Stdio::null())
            .stdout(log.reopen().unwrap())
            .stderr(log.reopen().unwrap())
            .spawn()
            .unwrap();
        let started = std::time::Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if started.elapsed() > std::time::Duration::from_secs(30) {
                let _ = child.kill();
                let _ = child.wait();
                panic!("the write is still waiting");
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        let said = std::fs::read_to_string(log.path()).unwrap();
        assert!(status.success() && said.contains("1 passed"), "{said}");
    }

    fn in_issue1613_process(test: &str, scenario: fn()) {
        const MARKER: &str = "G3_ISSUE1613_OWN_PROCESS";
        if std::env::var_os(MARKER).is_some() {
            scenario();
            return;
        }
        let scratch = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/scratch/issue1613-startup-unit")
            .join(format!("{}-{test}", std::process::id()));
        std::fs::create_dir_all(&scratch).unwrap();
        let (_, module) = module_path!().split_once("::").unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("{module}::{test}"), "--nocapture"])
            .env_clear()
            .env(MARKER, "1")
            .env("HOME", &scratch)
            .env("TMPDIR", &scratch)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn issue1613_terminal_base_snapshot_includes_held_values() {
        in_issue1613_process(
            "issue1613_terminal_base_snapshot_includes_held_values",
            || {
                const VALUE: &str = "H1613_HELD_VALUE_CANARY_4f8a";
                super::hold_for_test(BTreeMap::from([(
                    "FAKE_HELD_KEY_NAME".to_string(),
                    VALUE.to_string(),
                )]));
                match super::terminal_base_snapshot("--api-key-env", ["commandagent"]) {
                    crate::sensitive_data::TerminalBaseSnapshot::Ready(values) => {
                        assert!(
                            values.iter().any(|value| value == VALUE),
                            "held value missing from BASE"
                        );
                    }
                    crate::sensitive_data::TerminalBaseSnapshot::Failed { .. } => {
                        panic!("BASE unexpectedly failed")
                    }
                }
            },
        );
    }

    #[test]
    fn issue1613_terminal_extra_values_are_installed_for_redaction() {
        in_issue1613_process(
            "issue1613_terminal_extra_values_are_installed_for_redaction",
            || {
                const NAME: &str = "H1613_EXTRA_KEY_ENV";
                const VALUE: &str = "H1613_EXTRA_VALUE_CANARY_6b2e";
                super::hold_for_test(BTreeMap::from([(NAME.to_string(), VALUE.to_string())]));
                super::record_terminal_redaction_key_env(Some(NAME));
                match crate::sensitive_data::redact_terminal_text(
                    VALUE,
                    crate::sensitive_data::RedactionMode::FinalError,
                ) {
                    crate::sensitive_data::TerminalRedaction::Redacted(text) => {
                        assert!(!text.contains(VALUE), "{text}");
                        assert!(text.contains("<redacted>"), "{text}");
                    }
                    crate::sensitive_data::TerminalRedaction::Unavailable(sentence) => {
                        panic!("unexpected unavailable: {sentence}")
                    }
                }
            },
        );
    }

    #[test]
    fn terminal_argument_key_env_names_trims_surrounding_whitespace() {
        let names = super::argument_key_env_names(
            [
                "commandagent",
                "--api-key-env",
                "  MYKEY  ",
                "--api-key-env= OTHER ",
            ],
            super::CLI_API_KEY_ENV_FLAG,
        );
        assert_eq!(names, vec!["MYKEY".to_string(), "OTHER".to_string()]);
    }

    #[test]
    fn terminal_argument_key_env_names_collects_all_forms_and_stops_at_double_dash() {
        let names = super::argument_key_env_names(
            [
                "commandagent",
                "--api-key-env",
                "FIRST_KEY_NAME",
                "--api-key-env=SECOND_KEY_NAME",
                "--api-key-env",
                "BAD-NAME",
                "--api-key-env=",
                "--api-key-env",
                "--api-key-env=THIRD_KEY_NAME",
                "--",
                "--api-key-env",
                "AFTER_DOUBLE_DASH",
            ],
            super::CLI_API_KEY_ENV_FLAG,
        );
        assert_eq!(
            names,
            vec![
                "FIRST_KEY_NAME".to_string(),
                "SECOND_KEY_NAME".to_string(),
                "THIRD_KEY_NAME".to_string()
            ]
        );

        let gui_names = super::argument_key_env_names(
            [
                "gui_server",
                "--openai-compatible-api-key-env=GUI_KEY_NAME",
                "--openai-compatible-api-key-env",
                "_underscore_name1",
            ],
            super::GUI_API_KEY_ENV_FLAG,
        );
        assert_eq!(
            gui_names,
            vec!["GUI_KEY_NAME".to_string(), "_underscore_name1".to_string()]
        );
    }

    #[test]
    fn terminal_values_skip_short_and_keep_reserved_values() {
        let mut values = Vec::new();
        super::push_terminal_value(&mut values, "short");
        super::push_terminal_value(&mut values, "<redacted>");
        assert_eq!(values, vec!["<redacted>".to_string()]);
    }

    #[test]
    fn terminal_refusal_reason_only_uses_path_and_reason_kinds() {
        let path = "/fake/home/.commandagent/credentials.env".to_string();
        let read = crate::sensitive_data::CollectionRefusal::Read {
            path: path.clone(),
            message: "credentials.env is accessible by group or others; use mode 0600".to_string(),
        };
        assert_eq!(
            super::terminal_refusal_reason(&read),
            Some(read.to_string())
        );
        let large = crate::sensitive_data::CollectionRefusal::FileTooLarge {
            path: path.clone(),
            limit: 1024,
        };
        assert_eq!(
            super::terminal_refusal_reason(&large),
            Some(large.to_string())
        );
        for refusal in [
            crate::sensitive_data::CollectionRefusal::TooManyFiles { limit: 64 },
            crate::sensitive_data::CollectionRefusal::TooManyValues { limit: 1024 },
            crate::sensitive_data::CollectionRefusal::CredentialTooShort {
                name: "FAKE_SECRET_NAME".to_string(),
                limit: 8,
            },
            crate::sensitive_data::CollectionRefusal::ReservedValue {
                name: "FAKE_SECRET_NAME".to_string(),
            },
        ] {
            assert_eq!(super::terminal_refusal_reason(&refusal), None);
        }
    }
}
