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
use std::collections::{BTreeMap, BTreeSet};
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

/// A piece of a registered value this many characters long or longer (counted
/// as in [`MIN_GENERIC_SECRET_LEN`]) is replaced too, so a slice of it
/// (`head -c`, `cut`, a range or byte cap) does not show it. A piece is taken
/// from one line of the value: a shorter line of a multiline value is matched
/// only with the whole value. A value no longer than this is matched whole
/// only. A shorter slice, and encoded or reordered output (`rev`, `base64`,
/// `fold`, hex dumps), is not followed. A value under a non-credential name
/// has pieces only where it can be a key (see `plain_values`).
///
/// Chosen from a count of the other lines it replaces in this repository
/// (1.1 million lines): none for random tokens of any length; on average at
/// most 0.07% of lines per value for values that are ordinary text, such as a
/// URL.
pub const MIN_SECRET_FRAGMENT_LEN: usize = 16;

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
    /// Values known only under a non-credential name. A value in neither kind
    /// of place (a credential name, or a source that does not say) is treated
    /// as a credential.
    plain: BTreeSet<String>,
    /// Built on the first scrub after the values change.
    fragments: OnceLock<Arc<fragments::FragmentIndex>>,
}

impl Default for SecretCatalog {
    fn default() -> Self {
        Self {
            values: Vec::new(),
            marker: REDACTED.to_string(),
            plain: BTreeSet::new(),
            fragments: OnceLock::new(),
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
        self.try_push_plain(value)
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
            self.try_push_from(other, value)?;
        }
        Ok(())
    }

    /// Merge another catalog's values, dropping silently on overflow.
    pub fn merge(&mut self, other: &SecretCatalog) {
        for value in &other.values {
            let _ = self.try_push_from(other, value);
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

    /// Replace every registered value with the marker, and every piece of one
    /// that is at least [`MIN_SECRET_FRAGMENT_LEN`] characters long. A region with
    /// a whole value becomes one marker; a region of pieces only keeps its
    /// line breaks.
    pub fn scrub(&self, text: &str) -> String {
        let mut spans = self.fragment_spans(text);
        if spans.is_empty() {
            return redaction::scrub_text(self, text);
        }
        let whole = self.whole_spans(text);
        spans.extend_from_slice(&whole);
        fragments::splice(&self.marker, text, spans, &whole)
    }

    /// [`Self::scrub`] that keeps every line break, so line numbers and line
    /// ranges of the result are those of `text`. For file content that is
    /// numbered or cut afterwards.
    pub fn scrub_preserving_lines(&self, text: &str) -> String {
        if text.is_empty() || self.is_empty() {
            return text.to_string();
        }
        let mut spans = self.whole_spans(text);
        spans.extend(self.fragment_spans(text));
        fragments::splice(&self.marker, text, spans, &[])
    }

    /// Occurrences of whole values. Building the automaton costs more than one
    /// scan per value on a short text.
    fn whole_spans(&self, text: &str) -> Vec<(usize, usize)> {
        if text.len() < 8 * 1024 {
            redaction::occurrence_spans_scan(&self.values, text)
        } else {
            redaction::occurrence_spans_automaton(&self.values, text)
        }
    }

    fn fragment_spans(&self, text: &str) -> Vec<(usize, usize)> {
        if text.len() < MIN_SECRET_FRAGMENT_LEN || self.max_value_len() <= MIN_SECRET_FRAGMENT_LEN {
            return Vec::new();
        }
        self.fragments
            .get_or_init(|| Arc::new(fragments::FragmentIndex::new(&self.values, &self.plain)))
            .spans(text)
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

    fn try_push_from(
        &mut self,
        other: &SecretCatalog,
        value: &str,
    ) -> Result<(), RegistrationRefusal> {
        if other.plain.contains(value) {
            self.try_push_plain(value)
        } else {
            self.try_push(value)
        }
    }

    /// Add a value under a non-credential name. A value already held as a
    /// credential stays one.
    fn try_push_plain(&mut self, value: &str) -> Result<(), RegistrationRefusal> {
        if self.values.iter().any(|existing| existing == value) {
            return Ok(());
        }
        self.try_push(value)?;
        self.plain.insert(value.to_string());
        Ok(())
    }

    /// Add a credential value, or make a held value one.
    fn try_push(&mut self, value: &str) -> Result<(), RegistrationRefusal> {
        if self.values.iter().any(|existing| existing == value) {
            if self.plain.remove(value) {
                self.fragments = OnceLock::new();
            }
            return Ok(());
        }
        if self.values.len() >= MAX_CATALOG_VALUES {
            return Err(RegistrationRefusal::CatalogFull {
                limit: MAX_CATALOG_VALUES,
            });
        }
        self.values.push(value.to_string());
        self.fragments = OnceLock::new();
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

/// Which part of a value under a non-credential name can be secret.
///
/// Most such values are settings (a URL, `host:port`, a path, a model name,
/// a sentence). Their pieces are ordinary source text, so they are matched
/// whole only. A value that cannot be told apart from a key keeps its pieces.
mod plain_values {
    /// The longest part of a word of a model name or a sentence.
    const MAX_WORD_PART: usize = 12;

    /// The slices of `value` whose pieces are secret.
    pub(super) fn secret_parts(value: &str) -> Vec<&str> {
        let tokens = value
            .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
            .filter(|token| !token.is_empty())
            .collect::<Vec<_>>();
        let sentence = tokens.len() > 1;
        let mut parts = Vec::new();
        for token in tokens {
            if let Some(url) = url_secret_parts(token) {
                parts.extend(url);
            } else if is_path(token) {
                parts.extend(token.split(['/', '\\']).filter(|part| looks_random(part)));
            } else if let Some(path) = host_path(token) {
                parts.extend(path.split('/').filter(|part| looks_random(part)));
            } else if !(is_host(token) || is_model_name(token) || (sentence && is_word(token))) {
                // Not told apart from a key: the whole value keeps its pieces.
                return vec![value];
            }
        }
        parts
    }

    /// For a URL: its userinfo, its query or fragment, and the path segments
    /// that look random. Never the scheme, host, or port.
    fn url_secret_parts(token: &str) -> Option<Vec<&str>> {
        let token = token.trim_matches(['"', '\'']);
        let (scheme, rest) = token.split_once("://")?;
        if scheme.is_empty()
            || !scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        {
            return None;
        }
        let (rest, query) = match rest.find(['?', '#']) {
            Some(at) => (&rest[..at], &rest[at + 1..]),
            None => (rest, ""),
        };
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        let (userinfo, host) = authority.rsplit_once('@').unwrap_or(("", authority));
        // A `:` that is not followed by a port, with an `@` further on, is a
        // password with a raw `/` in it: not a URL that can be taken apart.
        let port_is_number = host.rsplit_once(':').is_none_or(|(_, port)| {
            port.chars().all(|c| c.is_ascii_digit()) || port.ends_with(']')
        });
        if !port_is_number && path.contains('@') {
            return None;
        }
        let mut parts = vec![userinfo, query];
        parts.extend(path.split('/').filter(|segment| looks_random(segment)));
        parts.retain(|part| !part.is_empty());
        Some(parts)
    }

    /// The path of a URL written without a scheme: `example.com/org/name`.
    fn host_path(token: &str) -> Option<&str> {
        let (host, path) = token.split_once('/')?;
        (is_host(host) && !path.contains(['=', '@', '?'])).then_some(path)
    }

    fn is_path(token: &str) -> bool {
        ["/", "./", "../", "~/", ".\\"]
            .iter()
            .any(|start| token.starts_with(start))
            || token.get(1..3) == Some(":\\")
    }

    /// `name.example.com`, `localhost:5432`, `10.0.0.1:80`.
    fn is_host(token: &str) -> bool {
        let (host, port) = match token.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (token, None),
        };
        !host.is_empty()
            && host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
            && match port {
                Some(port) => !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()),
                None => host.contains('.') && host.split('.').all(is_word),
            }
    }

    /// Short parts, a digit, and a part that is a word: `claude-x-4-5`,
    /// `name3.6:35b-mlx`. A UUID or a hex string has no such word.
    fn is_model_name(token: &str) -> bool {
        is_word(token)
            && token.chars().any(|c| c.is_ascii_digit())
            && token
                .split(|c: char| !c.is_ascii_alphabetic())
                .any(|part| part.len() >= 3 && part.chars().any(|c| !c.is_ascii_hexdigit()))
    }

    /// ASCII text whose parts between punctuation are short and do not mix
    /// upper case, lower case, and digits.
    fn is_word(token: &str) -> bool {
        token.is_ascii()
            && !token.contains(['=', '@'])
            && token
                .split(|c: char| !c.is_ascii_alphanumeric())
                .all(|part| part.len() <= MAX_WORD_PART && !mixes_three(part))
    }

    fn mixes_three(text: &str) -> bool {
        text.chars().any(|c| c.is_ascii_uppercase())
            && text.chars().any(|c| c.is_ascii_lowercase())
            && text.chars().any(|c| c.is_ascii_digit())
    }

    /// A path segment that reads like a key: upper, lower, and digits, or a
    /// long unbroken run of letters and digits.
    fn looks_random(segment: &str) -> bool {
        segment.chars().count() >= super::MIN_SECRET_FRAGMENT_LEN
            && (mixes_three(segment)
                || segment
                    .split(|c: char| !c.is_ascii_alphanumeric())
                    .any(|run| {
                        run.len() >= super::MIN_SECRET_FRAGMENT_LEN
                            && run.chars().any(|c| c.is_ascii_digit())
                            && run.chars().any(|c| c.is_ascii_alphabetic())
                    }))
    }
}

/// Pieces of registered values (see [`MIN_SECRET_FRAGMENT_LEN`]).
///
/// Every piece of at least that length is covered by windows of exactly that
/// length, so the index holds the windows of the longer values and a text is
/// scanned once. A window stays within a line, and one that is the product's
/// own fixed text is not a piece: a value can hold a label
/// (`Command: <value>`), and the label stays.
mod fragments {
    use super::MIN_SECRET_FRAGMENT_LEN as LEN;
    use std::collections::{BTreeSet, HashSet};
    use std::sync::OnceLock;

    /// The fixed values config selects, from each enum's own `ALL`.
    fn config_values() -> impl Iterator<Item = &'static str> {
        use crate::config::{OllamaThink, OpenAiApi, PlanPreset, PromptLayout};

        let think = OllamaThink::ALL.into_iter().map(OllamaThink::as_str);
        let api = OpenAiApi::ALL.into_iter().map(OpenAiApi::as_str);
        let layout = PromptLayout::ALL.into_iter().map(PromptLayout::as_str);
        let preset = PlanPreset::ALL.into_iter().map(PlanPreset::as_str);
        think.chain(api).chain(layout).chain(preset)
    }

    /// The product's own public names: every provider name, every profile name
    /// the product registers, and the fixed values config selects. Their
    /// windows are fixed text, so a name wholly inside one is not a piece of a
    /// registered value and is neither redacted nor refused.
    fn public_names() -> impl Iterator<Item = &'static str> {
        use crate::onboarding::write_config::PresetProvider;
        use crate::planner::profile_descriptor::PROFILE_DESCRIPTORS;

        let providers = PresetProvider::ALL.into_iter().map(PresetProvider::as_str);
        let profiles = PROFILE_DESCRIPTORS.iter().flat_map(|descriptor| {
            std::iter::once(descriptor.canonical)
                .chain(std::iter::once(descriptor.display_name_ja))
                .chain(descriptor.aliases.iter().copied())
        });
        providers
            .chain(profiles)
            .chain(config_values())
            .filter(|name| name.chars().count() >= LEN)
    }

    /// The windows of the fixed identifiers, labels, report pieces, and public
    /// names, with the markup and separator a report writes around a label.
    fn fixed_windows() -> &'static HashSet<Box<str>> {
        static FIXED: OnceLock<HashSet<Box<str>>> = OnceLock::new();
        FIXED.get_or_init(|| {
            let labels = super::FIXED_LABELS
                .iter()
                .flat_map(|label| [format!("- {label}: "), format!("## {label}")]);
            super::FIXED_IDENTIFIERS
                .iter()
                .map(ToString::to_string)
                .chain(labels)
                .chain(crate::eval_events::masked_report_pieces().iter().cloned())
                .chain(public_names().map(str::to_string))
                .flat_map(|text| {
                    windows(&text)
                        .map(|(from, to)| Box::from(&text[from..to]))
                        .collect::<Vec<_>>()
                })
                .collect()
        })
    }

    pub(super) struct FragmentIndex {
        windows: HashSet<Box<str>>,
        /// One bit per pair of bytes that ends a window, to skip most
        /// positions without hashing.
        tails: Box<[u64; 1024]>,
    }

    /// The byte ranges of every `LEN`-character window of `text`.
    fn windows(text: &str) -> impl Iterator<Item = (usize, usize)> + '_ {
        let ends = text
            .char_indices()
            .map(|(at, _)| at)
            .chain(std::iter::once(text.len()))
            .skip(LEN);
        text.char_indices().map(|(at, _)| at).zip(ends)
    }

    fn tail_bit(window: &str) -> (usize, u64) {
        let bytes = window.as_bytes();
        let pair = u16::from_le_bytes([bytes[bytes.len() - 2], bytes[bytes.len() - 1]]);
        (usize::from(pair) / 64, 1 << (pair % 64))
    }

    impl FragmentIndex {
        pub(super) fn new(values: &[String], plain: &BTreeSet<String>) -> Self {
            let mut index = Self {
                windows: HashSet::new(),
                tails: Box::new([0u64; 1024]),
            };
            let lines = values
                .iter()
                .filter(|value| value.chars().count() > LEN)
                .flat_map(|value| {
                    if plain.contains(value) {
                        super::plain_values::secret_parts(value)
                    } else {
                        vec![value.as_str()]
                    }
                })
                .flat_map(|part| part.split(['\n', '\r']));
            for line in lines {
                for (from, to) in windows(line) {
                    let window = &line[from..to];
                    let (word, bit) = tail_bit(window);
                    index.tails[word] |= bit;
                    index.windows.insert(window.into());
                }
            }
            index
        }

        /// Merged byte ranges of `text` covered by a window of a value.
        pub(super) fn spans(&self, text: &str) -> Vec<(usize, usize)> {
            let mut spans: Vec<(usize, usize)> = Vec::new();
            for (from, to) in windows(text) {
                let window = &text[from..to];
                let (word, bit) = tail_bit(window);
                if self.tails[word] & bit == 0
                    || !self.windows.contains(window)
                    || fixed_windows().contains(window)
                {
                    continue;
                }
                match spans.last_mut() {
                    Some(last) if from <= last.1 => last.1 = to,
                    _ => spans.push((from, to)),
                }
            }
            spans
        }
    }

    fn merge(mut spans: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
        spans.sort_unstable();
        let mut merged: Vec<(usize, usize)> = Vec::new();
        for (start, end) in spans {
            match merged.last_mut() {
                Some(last) if start <= last.1 => last.1 = last.1.max(end),
                _ => merged.push((start, end)),
            }
        }
        merged
    }

    fn mark(out: &mut String, marker: &str) {
        if !out.ends_with(marker) {
            out.push_str(marker);
        }
    }

    /// One marker per line of `text`, keeping the line breaks and the space
    /// around each line's text. A window of a value may start or end with
    /// space that only separates it from its surroundings.
    ///
    /// `beside_whole` is the rest of a region that holds a whole value. There
    /// punctuation alone stays too, so a window that reaches from the value
    /// into a label does not take the label's separator (`: `) with it.
    fn mark_lines(out: &mut String, marker: &str, text: &str, beside_whole: bool) {
        for line in text.split_inclusive('\n') {
            let body = line.trim();
            if body.is_empty() || (beside_whole && !body.chars().any(char::is_alphanumeric)) {
                out.push_str(line);
                continue;
            }
            let before = line.len() - line.trim_start().len();
            out.push_str(&line[..before]);
            mark(out, marker);
            out.push_str(&line[before + body.len()..]);
        }
    }

    /// Replace `spans` with `marker`. Each region of `whole` becomes one
    /// marker, as an exact scrub writes it; the rest of `spans` keeps its line
    /// breaks.
    pub(super) fn splice(
        marker: &str,
        text: &str,
        spans: Vec<(usize, usize)>,
        whole: &[(usize, usize)],
    ) -> String {
        let whole = merge(whole.to_vec());
        let mut whole = whole.iter().copied().peekable();
        let mut out = String::with_capacity(text.len());
        let mut cursor = 0usize;
        for (start, end) in merge(spans) {
            out.push_str(&text[cursor..start]);
            cursor = start;
            let beside_whole = whole.peek().is_some_and(|span| span.0 < end);
            while let Some((from, to)) = whole.next_if(|span| span.0 < end) {
                mark_lines(&mut out, marker, &text[cursor..from], beside_whole);
                mark(&mut out, marker);
                cursor = to;
            }
            mark_lines(&mut out, marker, &text[cursor..end], beside_whole);
            cursor = end;
        }
        out.push_str(&text[cursor..]);
        out
    }

    #[cfg(test)]
    mod public_name_tests {
        use super::*;
        use crate::config::{OllamaThink, OpenAiApi, PlanPreset, PromptLayout};

        /// The names the hand-written arrays listed before they were derived
        /// from `ALL`.
        const LISTED_BY_HAND: [&str; 11] = [
            "true",
            "false",
            "low",
            "medium",
            "high",
            "chat_completions",
            "responses",
            "legacy",
            "stable",
            "none",
            "profile",
        ];

        #[test]
        fn config_values_are_the_ones_listed_by_hand() {
            assert_eq!(OllamaThink::ALL.len(), 5);
            assert_eq!(OpenAiApi::ALL.len(), 2);
            assert_eq!(PromptLayout::ALL.len(), 2);
            assert_eq!(PlanPreset::ALL.len(), 2);
            assert_eq!(config_values().count(), LISTED_BY_HAND.len());
            assert_eq!(
                config_values().collect::<BTreeSet<_>>(),
                BTreeSet::from(LISTED_BY_HAND)
            );
        }

        #[test]
        fn public_names_are_unchanged() {
            use crate::onboarding::write_config::PresetProvider;
            use crate::planner::profile_descriptor::PROFILE_DESCRIPTORS;

            let mut expected: BTreeSet<&str> = PresetProvider::ALL
                .into_iter()
                .map(PresetProvider::as_str)
                .chain(LISTED_BY_HAND)
                .collect();
            for descriptor in PROFILE_DESCRIPTORS.iter() {
                expected.extend([descriptor.canonical, descriptor.display_name_ja]);
                expected.extend(descriptor.aliases.iter().copied());
            }
            expected.retain(|name| name.chars().count() >= LEN);
            assert_eq!(public_names().collect::<BTreeSet<_>>(), expected);
        }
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

    pub fn scrub_preserving_lines(&self, text: &str) -> String {
        self.catalog.scrub_preserving_lines(text)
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

/// File content with registered values and their pieces replaced, line breaks
/// kept, using the scope of `root`. Call it on the whole content before any
/// line selection, numbering or cap.
pub(crate) fn scrub_file_content(root: &Path, content: String) -> String {
    match active_for(Some(root)) {
        Some(context) => context.scrub_preserving_lines(&content),
        None => content,
    }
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
