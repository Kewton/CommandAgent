//! Run-scoped secret value catalog and the single exact-value scrub.
//!
//! Issue #504 owns this leaf. It replaces format-guessing redaction with one
//! exact-value scrub shared by every persistence and display boundary. #543
//! and #544 consume the catalog/context, the whole-value scrub, the stream
//! carry, and the runnable-YAML/identity refusal declared here.
//!
//! Design invariants:
//! - Values are registered per run. A process-global singleton never merges
//!   one workspace's secrets into another's catalog; the registry is keyed by
//!   the scope (workspace root and events path) that registered it, and the
//!   minimal-loop entry resolves its own workspace's scope, never another
//!   run's thread-local one.
//! - [`SecretCatalog`] never prints its values through `Debug`.
//! - Only values at least [`MIN_GENERIC_SECRET_LEN`] characters long are
//!   secrets. A shorter credential value is refused at the source; a shorter
//!   non-secret is simply not registered.
//! - A credential value that collides with a fixed identifier is refused at the
//!   source, and a non-credential value that collides is not registered. See
//!   [`fixed_identifiers`].
//! - Every registered value is replaced by an exact match with a marker chosen
//!   so it contains no registered value; re-applying the scrub is idempotent.

mod fixed_identifiers;
mod label_inventory;
mod redaction;
mod report_scope;
pub(crate) mod terminal;
#[cfg(test)]
mod tests;

pub use fixed_identifiers::{
    FIXED_IDENTIFIERS, FIXED_LABELS, FIXED_SCHEMA_CONTAINERS, FIXED_SCHEMA_KEYS,
    MIN_FIXED_LABEL_FRAGMENT_LEN, collides_with_fixed_identifier, collides_with_fixed_label,
    collides_with_report_piece, is_fixed_container, is_fixed_identifier, is_fixed_label,
    is_fixed_schema_key,
};
pub use label_inventory::{assert_rendered_labels_are_reserved, rendered_label_inventory};
pub use redaction::{
    CollectionFailure, CollectionRefusal, DotenvCollection, RegistrationRefusal, ReservedKind,
    RunnableSecretRefusal, SecretScrubError, StreamScrubber, collect_scoped_dotenv, parse_dotenv,
    refuse_identity, refuse_runnable, runnable_yaml_contains_secret, scrub_yaml_value,
};
pub use report_scope::{
    report_context, report_context_for, report_still_holds, safe_masking_marker,
    safe_report_separator_line,
};
pub use terminal::{
    RedactionMode, TERMINAL_REDACTION_UNAVAILABLE, TerminalBaseSnapshot, TerminalRedaction,
    install_terminal_base, install_terminal_extra_values, redact_argument_error_text,
    redact_terminal_text,
};

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::ThreadId;

/// The default marker the exact-value scrub substitutes when no registered
/// value collides with it. Use [`SecretCatalog::marker`] for the actual marker.
pub const REDACTED: &str = "<redacted>";

/// Minimum length for a value to be treated as a secret, counted in Unicode
/// scalar values (characters), not UTF-8 bytes. A shorter credential value is
/// refused at the source instead of being registered, so it never corrupts a
/// fixed identifier.
pub const MIN_GENERIC_SECRET_LEN: usize = 8;

/// Bounded root dotenv collection limits (mirrors the corpus contract).
pub const MAX_DOTENV_FILES: usize = 64;
pub const MAX_DOTENV_BYTES: usize = 1024 * 1024;
pub const MAX_CATALOG_VALUES: usize = 1024;

/// Candidate markers, tried in order; the first that contains no registered
/// value wins. The fallback is a single character no registered value contains.
pub(super) const MARKER_CANDIDATES: [&str; 4] =
    ["<redacted>", "[redacted]", "[hidden]", "«hidden»"];

/// True when `value` equals one of the reserved marker candidates. A credential
/// value equal to one of these is refused at the source.
pub fn is_marker_candidate(value: &str) -> bool {
    MARKER_CANDIDATES.contains(&value)
}

/// Case-insensitive credential-name predicate used to decide that a value is a
/// credential (a secret) rather than an ordinary dotenv value.
pub fn is_credential_name(name: &str) -> bool {
    let upper = name.trim().to_ascii_uppercase();
    [
        "TOKEN",
        "API_KEY",
        "APIKEY",
        "API-KEY",
        "SECRET",
        "PASSWORD",
        "PASSWD",
        "CREDENTIAL",
        "PRIVATE",
        "ACCESS_KEY",
    ]
    .iter()
    .any(|needle| upper.contains(needle))
}

/// The set of exact secret values owned by one run.
///
/// Duplicate removal, longest-first ordering, and case-sensitive byte
/// equality keep the replacement deterministic and UTF-8 safe.
#[derive(Clone)]
pub struct SecretCatalog {
    values: Vec<String>,
    marker: String,
}

impl Default for SecretCatalog {
    fn default() -> Self {
        Self {
            values: Vec::new(),
            marker: REDACTED.to_string(),
        }
    }
}

impl SecretCatalog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// The marker actually used for this catalog. It never contains a
    /// registered value.
    pub fn marker(&self) -> &str {
        &self.marker
    }

    /// Longest registered value in bytes. Zero when the catalog is empty.
    pub fn max_value_len(&self) -> usize {
        self.values.first().map(String::len).unwrap_or(0)
    }

    pub fn values(&self) -> &[String] {
        &self.values
    }

    /// Register a value leniently: a value shorter than
    /// [`MIN_GENERIC_SECRET_LEN`] characters is not a secret, and a value equal
    /// to a reserved marker or colliding with a fixed label or fixed report
    /// piece is not registered. Used by tests and by forced registration; the
    /// config path uses the checked [`Self::register_credential`] /
    /// [`Self::register_plain`].
    pub fn register(&mut self, value: &str) {
        let value = value.trim();
        if value.is_empty()
            || value.chars().count() < MIN_GENERIC_SECRET_LEN
            || is_marker_candidate(value)
            || fixed_identifiers::collides_with_fixed_label(value)
            || fixed_identifiers::collides_with_report_piece(value)
        {
            return;
        }
        let _ = self.try_push(value);
    }

    /// Register a value with only the length rule, for tests that need a
    /// fixed label or a marker candidate in the catalog (Issue #1079, Q-A).
    #[cfg(test)]
    pub(crate) fn register_unfiltered_for_test(&mut self, value: &str) {
        let value = value.trim();
        if value.is_empty() || value.chars().count() < MIN_GENERIC_SECRET_LEN {
            return;
        }
        let _ = self.try_push(value);
    }

    /// Register a credential value. A value shorter than
    /// [`MIN_GENERIC_SECRET_LEN`] characters, equal to a reserved marker, or
    /// colliding with a fixed identifier is refused. The refusal never names
    /// the value.
    pub fn register_credential(
        &mut self,
        name: &str,
        value: &str,
    ) -> Result<(), RegistrationRefusal> {
        let value = value.trim();
        if value.is_empty() {
            return Ok(());
        }
        if value.chars().count() < MIN_GENERIC_SECRET_LEN {
            return Err(RegistrationRefusal::TooShort {
                name: name.to_string(),
            });
        }
        if is_marker_candidate(value) {
            return Err(RegistrationRefusal::Reserved {
                name: name.to_string(),
                kind: ReservedKind::Marker,
            });
        }
        if collides_with_fixed_identifier(value) {
            return Err(RegistrationRefusal::Reserved {
                name: name.to_string(),
                kind: ReservedKind::FixedIdentifier,
            });
        }
        self.try_push(value)
    }

    /// Register a non-credential value only when it can be a secret: at least
    /// [`MIN_GENERIC_SECRET_LEN`] characters, not a reserved marker, and not
    /// colliding with a fixed identifier. Anything else is simply not a secret,
    /// so startup is never refused for a non-credential value.
    pub fn register_plain(&mut self, value: &str) -> Result<(), RegistrationRefusal> {
        let value = value.trim();
        if value.is_empty()
            || value.chars().count() < MIN_GENERIC_SECRET_LEN
            || is_marker_candidate(value)
            || collides_with_fixed_identifier(value)
        {
            return Ok(());
        }
        self.try_push(value)
    }

    /// Register a value from a named source using the credential/non-credential
    /// policy, ignoring any refusal.
    pub fn register_named(&mut self, name: &str, value: &str) {
        if is_credential_name(name) {
            let _ = self.register_credential(name, value);
        } else {
            let _ = self.register_plain(value);
        }
    }

    /// Merge another catalog's values, refusing on overflow.
    pub fn try_merge(&mut self, other: &SecretCatalog) -> Result<(), RegistrationRefusal> {
        for value in &other.values {
            self.try_push(value)?;
        }
        Ok(())
    }

    /// Merge another catalog's values, dropping silently on overflow.
    pub fn merge(&mut self, other: &SecretCatalog) {
        for value in &other.values {
            let _ = self.try_push(value);
        }
    }

    /// True when any registered value occurs in `text`.
    pub fn contains(&self, text: &str) -> bool {
        self.values
            .iter()
            .any(|value| text.contains(value.as_str()))
    }

    /// Byte offset of the first registered value in `text`, without revealing it.
    pub fn first_match(&self, text: &str) -> Option<usize> {
        self.values
            .iter()
            .filter_map(|value| text.find(value.as_str()))
            .min()
    }

    /// Replace every registered value with the marker.
    pub fn scrub(&self, text: &str) -> String {
        redaction::scrub_text(self, text)
    }

    /// Replace only merged registered-value spans containing a newline.
    pub fn scrub_multiline_text(&self, text: &str) -> String {
        redaction::scrub_multiline_text(self, text)
    }

    /// Replace registered values inside an object key.
    pub fn scrub_key(&self, key: &str) -> String {
        redaction::scrub_key(self, key)
    }

    /// Strict recursive scrub of a JSON value. Refuses (without leaking) a
    /// dynamic key that contains a secret, so callers that cannot project the
    /// value safely can treat the result as a failure.
    pub fn scrub_value(&self, value: &mut serde_json::Value) -> Result<(), SecretScrubError> {
        if self.is_empty() {
            return Ok(());
        }
        redaction::scrub_value_strict(self, value)
    }

    /// Lenient recursive scrub used at boundaries that cannot fail. A dynamic
    /// key that contains a secret is projected to a distinct safe key so no
    /// evidence is lost and unrelated keys are left unchanged.
    pub fn scrub_value_lenient(&self, value: &mut serde_json::Value) {
        if self.is_empty() {
            return;
        }
        redaction::scrub_value_lenient(self, value);
    }

    /// Lenient scrub for a row the eval-events writer is emitting itself. Only
    /// this entry point scopes the per-event schema keys by the root record's
    /// `event` (Issue #1106), so no other caller can claim them.
    pub fn scrub_event_lenient(&self, value: &mut serde_json::Value) {
        if self.is_empty() {
            return;
        }
        redaction::scrub_event_lenient(self, value);
    }

    /// Lenient recursive scrub for arbitrary free input (a tool call's
    /// arguments). No key is treated as a fixed schema identifier, so a
    /// registered secret is never preserved by name.
    pub fn scrub_value_free(&self, value: &mut serde_json::Value) {
        if self.is_empty() {
            return;
        }
        redaction::scrub_value_free(self, value);
    }

    /// Scrub a YAML value in place (all string scalars/keys).
    pub fn scrub_yaml(&self, value: &mut serde_yaml::Value) {
        if self.is_empty() {
            return;
        }
        redaction::scrub_yaml_value(self, value);
    }

    /// A redaction context sharing this catalog behind an `Arc`.
    pub fn context(self: &Arc<Self>) -> RedactionContext {
        RedactionContext {
            catalog: Arc::clone(self),
        }
    }

    fn try_push(&mut self, value: &str) -> Result<(), RegistrationRefusal> {
        if self.values.iter().any(|existing| existing == value) {
            return Ok(());
        }
        if self.values.len() >= MAX_CATALOG_VALUES {
            return Err(RegistrationRefusal::CatalogFull {
                limit: MAX_CATALOG_VALUES,
            });
        }
        self.values.push(value.to_string());
        self.values
            .sort_by(|left, right| right.len().cmp(&left.len()).then_with(|| left.cmp(right)));
        self.refresh_marker();
        Ok(())
    }

    /// Choose a marker that contains no registered value. The candidates are
    /// tried in order, then U+FFFD, then any other code point, so the final
    /// marker is collision-free for any finite catalog.
    fn refresh_marker(&mut self) {
        for candidate in MARKER_CANDIDATES {
            if !self
                .values
                .iter()
                .any(|value| candidate.contains(value.as_str()))
            {
                self.marker = candidate.to_string();
                return;
            }
        }
        if !self.values.iter().any(|value| value.contains('\u{fffd}')) {
            self.marker = "\u{fffd}".to_string();
            return;
        }
        for code in 1u32..=0x10ffff {
            if (0xd800..=0xdfff).contains(&code) {
                continue;
            }
            if let Some(character) = char::from_u32(code) {
                let candidate = character.to_string();
                if !self.values.iter().any(|value| value.contains(&candidate)) {
                    self.marker = candidate;
                    return;
                }
            }
        }
        self.marker = "\u{fffd}\u{fffe}".to_string();
    }
}

impl std::fmt::Debug for SecretCatalog {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let len = self.values.len();
        formatter
            .debug_struct("SecretCatalog")
            .field("values", &format_args!("<{len} redacted value(s)>"))
            .finish()
    }
}

/// A shareable handle to one run's catalog. Cheap to clone and safe to send to
/// provider worker threads.
#[derive(Clone, Default)]
pub struct RedactionContext {
    catalog: Arc<SecretCatalog>,
}

impl RedactionContext {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_catalog(catalog: SecretCatalog) -> Self {
        Self {
            catalog: Arc::new(catalog),
        }
    }

    pub fn catalog(&self) -> &SecretCatalog {
        &self.catalog
    }

    /// The shared catalog handle, for consumers that need to send it to a
    /// worker thread.
    pub fn catalog_arc(&self) -> Arc<SecretCatalog> {
        Arc::clone(&self.catalog)
    }

    pub fn is_empty(&self) -> bool {
        self.catalog.is_empty()
    }

    pub fn marker(&self) -> &str {
        self.catalog.marker()
    }

    pub fn scrub_text(&self, text: &str) -> String {
        self.catalog.scrub(text)
    }

    pub fn scrub_multiline_text(&self, text: &str) -> String {
        self.catalog.scrub_multiline_text(text)
    }

    pub fn scrub_key(&self, key: &str) -> String {
        self.catalog.scrub_key(key)
    }

    /// The standard strict scrub. A dynamic key that cannot be projected safely
    /// is refused rather than corrupted.
    pub fn scrub_value(&self, value: &mut serde_json::Value) -> Result<(), SecretScrubError> {
        self.catalog.scrub_value(value)
    }

    /// The lenient scrub for boundaries that cannot fail.
    pub fn scrub_value_lenient(&self, value: &mut serde_json::Value) {
        self.catalog.scrub_value_lenient(value);
    }

    /// The lenient scrub reserved to the eval-events writer's own rows.
    pub fn scrub_event_lenient(&self, value: &mut serde_json::Value) {
        self.catalog.scrub_event_lenient(value);
    }

    /// The lenient scrub for arbitrary free input (a tool call's arguments).
    pub fn scrub_value_free(&self, value: &mut serde_json::Value) {
        self.catalog.scrub_value_free(value);
    }

    pub fn contains(&self, text: &str) -> bool {
        self.catalog.contains(text)
    }

    /// A chunk-boundary-safe stream scrubber over this catalog.
    pub fn stream_scrubber(&self) -> StreamScrubber {
        StreamScrubber::new(Arc::clone(&self.catalog))
    }

    /// Refuses a runnable YAML/command value that contains a secret.
    pub fn refuse_runnable(&self, field: &str, text: &str) -> Result<(), RunnableSecretRefusal> {
        redaction::refuse_runnable(&self.catalog, field, text)
    }

    /// Refuses a confirmation identity that still contains a secret.
    pub fn refuse_identity(&self, field: &str, text: &str) -> Result<(), RunnableSecretRefusal> {
        redaction::refuse_identity(&self.catalog, field, text)
    }
}

impl std::fmt::Debug for RedactionContext {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RedactionContext")
            .field("catalog", &self.catalog)
            .finish()
    }
}

thread_local! {
    static CURRENT: RefCell<Option<RedactionContext>> = const { RefCell::new(None) };
}

fn registry() -> &'static Mutex<BTreeMap<String, RegisteredScope>> {
    static REGISTRY: OnceLock<Mutex<BTreeMap<String, RegisteredScope>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(BTreeMap::new()))
}

pub(super) fn try_terminal_current_values() -> Result<Vec<String>, ()> {
    CURRENT
        .try_with(|current| {
            let borrowed = current.try_borrow().map_err(|_| ())?;
            Ok(borrowed
                .as_ref()
                .map(|context| context.catalog().values().to_vec())
                .unwrap_or_default())
        })
        .map_err(|_| ())?
}

pub(super) fn try_terminal_registry_values(
    deadline: Option<std::time::Instant>,
) -> Result<Vec<String>, ()> {
    loop {
        match registry().try_lock() {
            Ok(guard) => {
                let mut values = Vec::new();
                for scope in guard.values() {
                    values.extend(scope.context.catalog().values().iter().cloned());
                }
                return Ok(values);
            }
            Err(std::sync::TryLockError::Poisoned(_)) => return Err(()),
            Err(std::sync::TryLockError::WouldBlock) => {
                let Some(deadline) = deadline else {
                    return Err(());
                };
                if std::time::Instant::now() >= deadline {
                    return Err(());
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn panic_while_holding_registry_lock_for_test(message: &str) {
    let _guard = registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    panic!("{message}");
}

#[cfg(test)]
pub(crate) fn with_registry_lock_for_test<R>(operation: impl FnOnce() -> R) -> R {
    let _guard = registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    operation()
}

/// One registered scope and the thread that installed it. The test-only reset
/// is per thread, so a reset cannot remove another thread's registration
/// (Issue #1197).
struct RegisteredScope {
    owner: ThreadId,
    context: RedactionContext,
}

fn register(key: String, owner: ThreadId, context: &RedactionContext) {
    registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(
            key,
            RegisteredScope {
                owner,
                context: context.clone(),
            },
        );
}

fn scope_key(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Install `catalog` as the active run scope, keyed by the workspace root and
/// events path so cross-thread `emit` calls can resolve it.
///
/// The thread-local current scope is what path-less snippet builders consult;
/// a provider worker thread must install its own captured context explicitly.
/// Each registry entry records the installing thread, so a test-only reset on
/// another thread leaves it in place.
pub fn install_scope(
    catalog: SecretCatalog,
    workspace_root: Option<&Path>,
    events_path: Option<&Path>,
) -> RedactionContext {
    let context = RedactionContext::from_catalog(catalog);
    let owner = std::thread::current().id();
    if let Some(root) = workspace_root {
        register(scope_key(root), owner, &context);
    }
    if let Some(path) = events_path {
        register(scope_key(path), owner, &context);
    }
    set_current(Some(context.clone()));
    context
}

/// Install a pre-built context as the thread-local current scope.
pub fn set_current(context: Option<RedactionContext>) {
    CURRENT.with(|current| *current.borrow_mut() = context);
}

/// The context active on this thread, if a run installed one.
pub fn current() -> Option<RedactionContext> {
    CURRENT.with(|current| current.borrow().clone())
}

/// The context registered for `path`, without any thread-local fallback. Used
/// by the run entry to reuse the scope that belongs to its own workspace.
pub fn registered_for(path: Option<&Path>) -> Option<RedactionContext> {
    let path = path?;
    let key = scope_key(path);
    registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&key)
        .map(|registered| registered.context.clone())
}

/// The context registered for `path` (or the workspace root), falling back to
/// [`current`]. This lets a product thread that never installed the scope find
/// it by the source it was handed.
pub fn active_for(path: Option<&Path>) -> Option<RedactionContext> {
    registered_for(path).or_else(current)
}

/// Scrub `text` with the active run scope when one exists.
pub fn scrub_active(text: &str) -> String {
    current()
        .map(|context| context.scrub_text(text))
        .unwrap_or_else(|| text.to_string())
}

/// The active run scope's marker, or the default when no scope is installed.
pub fn active_marker() -> String {
    current()
        .map(|context| context.marker().to_string())
        .unwrap_or_else(|| REDACTED.to_string())
}

/// Scrub with the staged config catalog alone. A report applies its own catalog
/// after this (Issue #1079).
pub fn config_staging_scrub(text: &str) -> String {
    config_staging::scrub(text)
}

/// Scrub with the staged config catalog and then the active run scope. Used
/// when a rejected config's error chain may embed a `${ENV}` expansion value.
pub fn scrub_everything(text: &str) -> String {
    scrub_active(&config_staging::scrub(text))
}

/// Remove the scopes the calling thread installed. Test-only; production never
/// clears scopes.
///
/// The registry is process-global, so one test's reset must not delete a scope
/// another test registered on its own thread (Issue #1197). A registration made
/// by this thread is still removed, so a test that relies on "reset leaves
/// nothing I installed" keeps that meaning.
#[doc(hidden)]
pub fn reset_scopes_for_tests() {
    let owner = std::thread::current().id();
    registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .retain(|_, registered| registered.owner != owner);
    set_current(None);
}

/// Staging for config secrets registered before `Config` is validated.
///
/// The CLI begins staging at the top of config resolution, so a `${ENV}`
/// expansion value is protected before the same resolution can reject an
/// invalid `base_url`. Values are moved into an installed scope only when the
/// config is accepted.
pub(crate) mod config_staging {
    use super::{RegistrationRefusal, SecretCatalog};
    use std::cell::RefCell;

    thread_local! {
        static STAGING: RefCell<Option<SecretCatalog>> = const { RefCell::new(None) };
    }

    /// Begin staging, discarding any previous unfinished staging.
    pub fn begin() {
        STAGING.with(|staging| *staging.borrow_mut() = Some(SecretCatalog::new()));
    }

    /// Stage a credential value; a too-short or reserved value is refused.
    pub fn register_credential(name: &str, value: &str) -> Result<(), RegistrationRefusal> {
        STAGING.with(|staging| match staging.borrow_mut().as_mut() {
            Some(catalog) => catalog.register_credential(name, value),
            None => Ok(()),
        })
    }

    /// Stage a non-credential value under the plain policy.
    pub fn register_plain(value: &str) -> Result<(), RegistrationRefusal> {
        STAGING.with(|staging| match staging.borrow_mut().as_mut() {
            Some(catalog) => catalog.register_plain(value),
            None => Ok(()),
        })
    }

    /// Merge a whole catalog into staging, refusing on overflow.
    pub fn try_merge(catalog: &SecretCatalog) -> Result<(), RegistrationRefusal> {
        STAGING.with(|staging| match staging.borrow_mut().as_mut() {
            Some(staging) => staging.try_merge(catalog),
            None => Ok(()),
        })
    }

    /// Take the staged catalog out of staging.
    pub fn take() -> SecretCatalog {
        STAGING.with(|staging| staging.borrow_mut().take().unwrap_or_default())
    }

    /// Scrub `text` with the staged catalog without consuming it.
    pub fn scrub(text: &str) -> String {
        STAGING.with(|staging| match staging.borrow().as_ref() {
            Some(catalog) => catalog.scrub(text),
            None => text.to_string(),
        })
    }

    /// Leniently scrub a JSON value with the staged catalog, without needing a
    /// run scope. Used by doctor details so staged secrets are removed even
    /// when configuration resolution failed.
    pub fn scrub_value_lenient(value: &mut serde_json::Value) {
        STAGING.with(|staging| {
            if let Some(catalog) = staging.borrow().as_ref() {
                catalog.scrub_value_lenient(value);
            }
        });
    }

    pub(super) fn try_values() -> Result<Vec<String>, ()> {
        STAGING
            .try_with(|staging| {
                let borrowed = staging.try_borrow().map_err(|_| ())?;
                Ok(borrowed
                    .as_ref()
                    .map(|catalog| catalog.values().to_vec())
                    .unwrap_or_default())
            })
            .map_err(|_| ())?
    }
}
