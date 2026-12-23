use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use commandagent::config::credentials_store::{self, StoreState};
use commandagent::sensitive_data::{self, RedactionContext, SecretCatalog, SecretScrubError};
use commandagent::tui::boundary_shell::confirmation::{ConfirmationIdentity, PackSelection};

static OPENAI_COMPATIBLE_KEY_ENV: OnceLock<Option<String>> = OnceLock::new();

/// Record the operator-pinned openai-compatible key variable name on this server
/// process so its exact value joins every GUI response's redaction catalog.
pub(super) fn configure_openai_compatible_key_env(name: Option<String>) {
    let _ = OPENAI_COMPATIBLE_KEY_ENV.set(name);
    let mut catalog = SecretCatalog::new();
    for name in BUILT_IN_PROVIDER_KEYS {
        if let Ok(value) = commandagent::config::load_process_api_key(name)
            && catalog.register_credential(name, &value).is_err()
        {
            warn_unregistrable_provider_key(name);
        }
    }
}

fn warn_unregistrable_provider_key(name: &str) {
    static WARNED: OnceLock<Mutex<BTreeSet<String>>> = OnceLock::new();
    let warned = WARNED.get_or_init(|| Mutex::new(BTreeSet::new()));
    let mut warned = warned
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if warned.insert(name.to_string()) {
        drop(warned);
        eprintln!("warning: provider key variable {name} cannot be registered for GUI redaction");
    }
}

pub(super) const EXECUTION_ROOT_LABEL: &str = "<execution-root>";

/// Displayed instead of projected content when the credentials store cannot be
/// loaded safely.
const WITHHELD_TEXT: &str =
    "[withheld: ~/.commandagent/credentials.env was refused; run commandagent --doctor]";

/// Built-in provider keys the run registers as credentials. Mirrors the shared
/// config sources so the GUI protects the same values a run would.
const BUILT_IN_PROVIDER_KEYS: [&str; 4] = [
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "LM_STUDIO_API_TOKEN",
    "ANTHROPIC_API_KEY",
];

/// Project a confirmation identity for display.
///
/// The projected copy scrubs every field (including the nested pins/pack/manifest
/// strings), not just the workspace. It is a display copy only: it is never
/// re-hashed and never used to authorise a dispatch.
pub(super) fn identity(
    identity: &ConfirmationIdentity,
    execution_root: &Path,
) -> ConfirmationIdentity {
    identity_for(identity, &projection(execution_root), execution_root)
}

fn identity_for(
    identity: &ConfirmationIdentity,
    projection: &Projection,
    execution_root: &Path,
) -> ConfirmationIdentity {
    let mut projected = identity.clone();
    let redact =
        |value: &mut String| *value = text_for(projection, std::mem::take(value), execution_root);
    redact(&mut projected.request);
    redact(&mut projected.workspace);
    redact(&mut projected.profile);
    redact(&mut projected.intent);
    redact(&mut projected.task_family);
    projected.route_bases.iter_mut().for_each(redact);
    redact(&mut projected.contract_ref);
    projected.contract_checks.iter_mut().for_each(redact);
    redact(&mut projected.band_rate);
    redact(&mut projected.band_arm);
    redact(&mut projected.band_measurement);
    redact(&mut projected.band_source);
    redact(&mut projected.full_meaning);
    redact(&mut projected.pins.planner_provider);
    redact(&mut projected.pins.planner_model);
    redact(&mut projected.pins.executor_provider);
    redact(&mut projected.pins.executor_model);
    redact(&mut projected.pins.preset);
    if let Some(base_url) = projected.pins.openai_compatible_base_url.as_mut() {
        redact(base_url);
    }
    if let PackSelection::Pinned {
        id,
        version,
        hash,
        point,
        ..
    } = &mut projected.pack
    {
        redact(id);
        redact(version);
        redact(hash);
        redact(point);
    }
    if let Some(manifest) = projected.draft_manifest.as_mut() {
        redact(&mut manifest.source);
        redact(&mut manifest.path);
        redact(&mut manifest.hash);
        redact(&mut manifest.assurance_ceiling);
        if let Some(base) = manifest.base_profile.as_mut() {
            redact(base);
        }
    }
    projected
}

/// Replace the execution root with its fixed label and scrub every registered
/// secret from the surrounding free text.
///
/// The label itself is a fixed marker: it is split out before the scrub, so a
/// registered value that is a substring of the label cannot corrupt it, and a
/// root path that itself contains a secret is replaced first so no fragment of
/// it survives.
pub(super) fn text(value: impl Into<String>, execution_root: &Path) -> String {
    text_for(&projection(execution_root), value, execution_root)
}

fn text_for(projection: &Projection, value: impl Into<String>, execution_root: &Path) -> String {
    match projection {
        Projection::Withheld => WITHHELD_TEXT.to_string(),
        Projection::Scrub(context) => text_with_context(context, value, execution_root),
    }
}

fn text_with_context(
    context: &RedactionContext,
    value: impl Into<String>,
    execution_root: &Path,
) -> String {
    let replaced = replace_execution_root(&value.into(), execution_root);
    scrub_around_label(context, &replaced)
}

fn replace_execution_root(value: &str, execution_root: &Path) -> String {
    let execution_root = execution_root.to_string_lossy();
    let mut projected = value.replace(execution_root.as_ref(), EXECUTION_ROOT_LABEL);
    if let Some(alias) = execution_root.strip_prefix("/private/") {
        projected = projected.replace(&format!("/{alias}"), EXECUTION_ROOT_LABEL);
    }
    projected
}

fn scrub_around_label(context: &RedactionContext, text: &str) -> String {
    if context.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(index) = rest.find(EXECUTION_ROOT_LABEL) {
        out.push_str(&context.scrub_text(&rest[..index]));
        out.push_str(EXECUTION_ROOT_LABEL);
        rest = &rest[index + EXECUTION_ROOT_LABEL.len()..];
    }
    out.push_str(&context.scrub_text(rest));
    out
}

#[derive(Clone)]
enum Projection {
    Scrub(RedactionContext),
    Withheld,
}

struct Withheld;

fn contexts() -> &'static Mutex<BTreeMap<PathBuf, Projection>> {
    static CONTEXTS: OnceLock<Mutex<BTreeMap<PathBuf, Projection>>> = OnceLock::new();
    CONTEXTS.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// The projection state that belongs to `root`.
///
/// An explicitly registered scope for exactly this root wins (tests and any
/// future in-process wiring install one); otherwise the catalog is derived from
/// the same sources a run uses, in the same slot order: the built-in provider
/// keys, the credentials store, and the bounded root dotenv. A refused or
/// overflowing store withholds every projected field. The lookup is keyed by
/// the root path and never falls back to the thread-local scope, so concurrent
/// requests for two workspaces keep their own catalogs and never mix them.
fn projection(root: &Path) -> Projection {
    if let Some(context) = sensitive_data::registered_for(Some(root)) {
        return Projection::Scrub(context);
    }
    {
        let cached = contexts()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(projection) = cached.get(root) {
            return projection.clone();
        }
    }
    let projection = projection_with(
        root,
        &process_provider_keys(),
        credentials_store::snapshot(),
    );
    contexts()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(root.to_path_buf(), projection.clone());
    projection
}

/// The secret catalog that belongs to `root`, kept for callers and tests that
/// only use the context type.
#[cfg(test)]
pub(super) fn context(root: &Path) -> RedactionContext {
    match projection(root) {
        Projection::Scrub(context) => context,
        Projection::Withheld => RedactionContext::from_catalog(SecretCatalog::new()),
    }
}

fn configured_key_env_name() -> Option<&'static str> {
    OPENAI_COMPATIBLE_KEY_ENV
        .get()
        .and_then(|configured| configured.as_deref())
}

fn process_provider_keys() -> Vec<(String, String)> {
    let mut names = BUILT_IN_PROVIDER_KEYS
        .iter()
        .map(|name| (*name).to_string())
        .collect::<Vec<_>>();
    if let Some(name) = configured_key_env_name()
        && !names.iter().any(|existing| existing == name)
    {
        names.push(name.to_string());
    }
    names
        .into_iter()
        .filter_map(|name| {
            commandagent::config::load_process_api_key(&name)
                .ok()
                .map(|value| (name, value))
        })
        .collect()
}

fn projection_with(
    root: &Path,
    process: &[(String, String)],
    store_state: &StoreState,
) -> Projection {
    match build_catalog_with(root, process, store_state) {
        Ok(catalog) => Projection::Scrub(RedactionContext::from_catalog(catalog)),
        Err(Withheld) => Projection::Withheld,
    }
}

fn build_catalog_with(
    root: &Path,
    process: &[(String, String)],
    store_state: &StoreState,
) -> Result<SecretCatalog, Withheld> {
    build_catalog_with_configured(root, process, store_state, configured_key_env_name())
}

fn build_catalog_with_configured(
    root: &Path,
    process: &[(String, String)],
    store_state: &StoreState,
    configured_key_env: Option<&str>,
) -> Result<SecretCatalog, Withheld> {
    let mut catalog = SecretCatalog::new();
    let mut configured_seen = false;
    for (name, value) in process {
        if configured_key_env == Some(name.as_str()) {
            configured_seen = true;
            catalog
                .register_credential(name, value)
                .map_err(|_| Withheld)?;
            catalog
                .register_credential("configured key variable name", name)
                .map_err(|_| Withheld)?;
        } else if catalog.register_credential(name, value).is_err() {
            warn_unregistrable_provider_key(name);
        }
    }
    if configured_key_env.is_some() && !configured_seen {
        return Err(Withheld);
    }
    match store_state {
        StoreState::Refused(_) => return Err(Withheld),
        StoreState::Loaded(store) => {
            if credentials_store::register_store(&mut catalog, store).is_err() {
                return Err(Withheld);
            }
        }
        StoreState::Absent | StoreState::Ignored(_) => {}
    }
    match sensitive_data::collect_scoped_dotenv(root) {
        Ok(collection) => catalog.merge(&collection.catalog),
        Err(failure) => catalog.merge(&failure.catalog),
    }
    Ok(catalog)
}

fn provider_key_redaction_catalog() -> SecretCatalog {
    let mut catalog = SecretCatalog::new();
    if let Some(name) = configured_key_env_name() {
        let _ = catalog.register_credential("configured key variable name", name);
    }
    for (name, value) in process_provider_keys() {
        if catalog.register_credential(&name, &value).is_err() {
            warn_unregistrable_provider_key(&name);
        }
    }
    catalog
}

/// Whether `value` contains the configured key's value or variable name, or a
/// registered provider-key value. Ordinary workspace `.env` values are not included.
pub(super) fn contains_provider_key_secret(value: &str) -> bool {
    let catalog = provider_key_redaction_catalog();
    !catalog.is_empty() && catalog.scrub(value) != value
}

/// Replace the execution root and scrub every registered secret from free text
/// (a document id/path or a short status string).
pub(super) fn redact_text(value: impl Into<String>, root: &Path) -> String {
    text(value, root)
}

/// Replace the execution root and remove registered secrets from a stored
/// document body while keeping its fixed schema keys intact.
///
/// A JSON object/array keeps its fixed `event`/`schema_version`/`status`/
/// `verdict`/`type` *key names*; a JSONL body keeps its per-line schema. Unlike
/// the schema-preserving scrub, **every string value is scrubbed**, including
/// the free text that sits in a root fixed key (`"status":"failed token=<secret>"`)
/// — otherwise a legacy document leaks through that key (#544 B-544-1). A
/// dynamic key that would expose a secret is still refused honestly (naming the
/// position, never the value) so a caller that cannot project the body safely
/// fails instead of emitting a corrupt document.
pub(super) fn redact_document(content: &str, root: &Path) -> Result<String, SecretScrubError> {
    redact_document_for(&projection(root), content, root)
}

fn redact_document_for(
    projection: &Projection,
    content: &str,
    root: &Path,
) -> Result<String, SecretScrubError> {
    match projection {
        Projection::Withheld => Ok(WITHHELD_TEXT.to_string()),
        Projection::Scrub(context) => redact_document_with(context, content, root),
    }
}

fn redact_document_with(
    context: &RedactionContext,
    content: &str,
    root: &Path,
) -> Result<String, SecretScrubError> {
    let replaced = replace_execution_root(content, root);
    if context.is_empty() {
        return Ok(replaced);
    }
    if let Some(mut value) = parse_container(&replaced) {
        context.scrub_value(&mut value)?;
        scrub_all_strings(context, &mut value);
        return Ok(serde_json::to_string(&value).unwrap_or(replaced));
    }
    if let Some(lines) = parse_jsonl_containers(&replaced) {
        let mut scrubbed = Vec::with_capacity(lines.len());
        for line in lines {
            let Some(mut value) = line.value else {
                scrubbed.push(line.raw);
                continue;
            };
            context.scrub_value(&mut value)?;
            scrub_all_strings(context, &mut value);
            scrubbed.push(serde_json::to_string(&value).unwrap_or(line.raw));
        }
        return Ok(join_lines(&replaced, scrubbed));
    }
    Ok(context.scrub_text(&replaced))
}

/// Like [`redact_document`] but never fails: a dynamic key is projected to a
/// distinct safe key. Used at boundaries that cannot report an error.
pub(super) fn redact_document_lenient(content: &str, root: &Path) -> String {
    redact_document_lenient_for(&projection(root), content, root)
}

fn redact_document_lenient_for(projection: &Projection, content: &str, root: &Path) -> String {
    match projection {
        Projection::Withheld => WITHHELD_TEXT.to_string(),
        Projection::Scrub(context) => redact_document_lenient_with(context, content, root),
    }
}

fn redact_document_lenient_with(context: &RedactionContext, content: &str, root: &Path) -> String {
    let replaced = replace_execution_root(content, root);
    if context.is_empty() {
        return replaced;
    }
    if let Some(mut value) = parse_container(&replaced) {
        context.scrub_value_lenient(&mut value);
        return serde_json::to_string(&value).unwrap_or(replaced);
    }
    if let Some(lines) = parse_jsonl_containers(&replaced) {
        let scrubbed = lines
            .into_iter()
            .map(|line| match line.value {
                Some(mut value) => {
                    context.scrub_value_lenient(&mut value);
                    serde_json::to_string(&value).unwrap_or(line.raw)
                }
                None => line.raw,
            })
            .collect();
        return join_lines(&replaced, scrubbed);
    }
    context.scrub_text(&replaced)
}

/// The display projection for a session event tail or artifact body.
///
/// Key names are preserved for a fixed schema key (so `event`/`status`/`verdict`
/// are never renamed) and a key that contains a secret is projected to a
/// distinct safe key; unlike the stored-document scrub it also removes a secret
/// that sits in a fixed key's free text (`"status":"failed token=<secret>"`),
/// which the schema-preserving scrub deliberately leaves alone.
pub(super) fn redact_display(content: &str, root: &Path) -> String {
    redact_display_for(&projection(root), content, root)
}

fn redact_display_for(projection: &Projection, content: &str, root: &Path) -> String {
    match projection {
        Projection::Withheld => WITHHELD_TEXT.to_string(),
        Projection::Scrub(context) => redact_display_with(context, content, root),
    }
}

fn redact_display_with(context: &RedactionContext, content: &str, root: &Path) -> String {
    let replaced = replace_execution_root(content, root);
    if context.is_empty() {
        return replaced;
    }
    if let Some(mut value) = parse_container(&replaced) {
        scrub_display_value(context, &mut value);
        return serde_json::to_string(&value).unwrap_or(replaced);
    }
    if let Some(lines) = parse_jsonl_containers(&replaced) {
        let scrubbed = lines
            .into_iter()
            .map(|line| match line.value {
                Some(mut value) => {
                    scrub_display_value(context, &mut value);
                    serde_json::to_string(&value).unwrap_or(line.raw)
                }
                None => context.scrub_text(&line.raw),
            })
            .collect();
        return join_lines(&replaced, scrubbed);
    }
    context.scrub_text(&replaced)
}

fn scrub_display_value(context: &RedactionContext, value: &mut serde_json::Value) {
    // Key names: a fixed schema key keeps its name, a key that contains a secret
    // is projected to a distinct safe key.
    context.scrub_value_lenient(value);
    // Values: every string is scrubbed, including the free text that sits in a
    // fixed schema key.
    scrub_all_strings(context, value);
}

fn scrub_all_strings(context: &RedactionContext, value: &mut serde_json::Value) {
    match value {
        serde_json::Value::String(text) => *text = context.scrub_text(text),
        serde_json::Value::Array(items) => {
            items
                .iter_mut()
                .for_each(|item| scrub_all_strings(context, item));
        }
        serde_json::Value::Object(map) => {
            map.values_mut()
                .for_each(|item| scrub_all_strings(context, item));
        }
        serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {}
    }
}

fn is_container(value: &serde_json::Value) -> bool {
    matches!(
        value,
        serde_json::Value::Object(_) | serde_json::Value::Array(_)
    )
}

fn parse_container(text: &str) -> Option<serde_json::Value> {
    serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .filter(is_container)
}

struct JsonLine {
    raw: String,
    value: Option<serde_json::Value>,
}

/// Parse a JSONL body when every non-empty line is a JSON container. Returns the
/// original line text alongside the parsed value so a line that cannot be parsed
/// is still scrubbed as text without losing the original bytes.
fn parse_jsonl_containers(text: &str) -> Option<Vec<JsonLine>> {
    let lines = text.lines().collect::<Vec<_>>();
    if !lines.iter().any(|line| !line.trim().is_empty()) {
        return None;
    }
    let mut parsed = Vec::with_capacity(lines.len());
    for line in lines {
        if line.trim().is_empty() {
            parsed.push(JsonLine {
                raw: line.to_string(),
                value: None,
            });
            continue;
        }
        let value = serde_json::from_str::<serde_json::Value>(line).ok();
        if value.as_ref().is_none_or(|value| !is_container(value)) {
            return None;
        }
        parsed.push(JsonLine {
            raw: line.to_string(),
            value,
        });
    }
    Some(parsed)
}

fn join_lines(original: &str, lines: Vec<String>) -> String {
    let mut out = lines.join("\n");
    if original.ends_with('\n') {
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const CANARY: &str = "H01_CANARY_JwtStyle_NonPrefix_29486";

    fn scope(root: &Path) -> RedactionContext {
        let mut catalog = SecretCatalog::new();
        catalog.register(CANARY);
        sensitive_data::install_scope(catalog, Some(root), None)
    }

    #[test]
    fn redacts_every_execution_root_occurrence() {
        let root = Path::new("/private/tmp/trial-root");

        assert_eq!(
            text(
                "workspace=/private/tmp/trial-root; events=/private/tmp/trial-root/.commandagent/runs/one/events.jsonl",
                root,
            ),
            "workspace=<execution-root>; events=<execution-root>/.commandagent/runs/one/events.jsonl"
        );
    }

    #[test]
    fn redacts_the_macos_private_path_alias() {
        assert_eq!(
            text(
                "workspace=/var/folders/example/trial-root",
                Path::new("/private/var/folders/example/trial-root"),
            ),
            "workspace=<execution-root>"
        );
    }

    #[test]
    fn json_document_keeps_fixed_schema_and_scrubs_free_fields() {
        let dir = tempfile::tempdir().unwrap();
        scope(dir.path());
        let document = format!(
            "{{\"event\":\"run_stop\",\"status\":\"completed\",\"verdict\":\"pass\",\"message\":\"{CANARY}\"}}"
        );

        let redacted = redact_document(&document, dir.path()).unwrap();

        assert!(!redacted.contains(CANARY), "{redacted}");
        let value: serde_json::Value = serde_json::from_str(&redacted).unwrap();
        assert_eq!(value["event"], "run_stop");
        assert_eq!(value["status"], "completed");
        assert_eq!(value["verdict"], "pass");
        assert_eq!(value["message"], "<redacted>");
    }

    #[test]
    fn jsonl_document_scrubs_each_line_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        scope(dir.path());
        let document = format!(
            "{{\"event\":\"run_start\",\"note\":\"{CANARY}\"}}\n{{\"event\":\"run_stop\",\"status\":\"completed\"}}\n"
        );

        let redacted = redact_document(&document, dir.path()).unwrap();
        assert!(!redacted.contains(CANARY), "{redacted}");
        assert!(redacted.contains("\"status\":\"completed\""), "{redacted}");
        assert_eq!(redact_document(&redacted, dir.path()).unwrap(), redacted);
    }

    #[test]
    fn a_dynamic_key_that_would_expose_a_secret_is_refused_without_leaking() {
        let dir = tempfile::tempdir().unwrap();
        scope(dir.path());
        let document = format!("{{\"event\":\"x\",\"{CANARY}\":1}}");

        let error = redact_document(&document, dir.path()).unwrap_err();
        assert!(!error.to_string().contains(CANARY), "{error}");
    }

    #[test]
    fn two_workspaces_keep_separate_catalogs() {
        let alpha = tempfile::tempdir().unwrap();
        let beta = tempfile::tempdir().unwrap();
        let mut alpha_catalog = SecretCatalog::new();
        alpha_catalog.register("alpha-only-secret");
        sensitive_data::install_scope(alpha_catalog, Some(alpha.path()), None);
        let mut beta_catalog = SecretCatalog::new();
        beta_catalog.register("beta-only-secret");
        sensitive_data::install_scope(beta_catalog, Some(beta.path()), None);

        assert!(context(alpha.path()).contains("alpha-only-secret"));
        assert!(!context(alpha.path()).contains("beta-only-secret"));
        assert!(context(beta.path()).contains("beta-only-secret"));
        assert!(!context(beta.path()).contains("alpha-only-secret"));
    }

    #[test]
    fn withheld_projection_returns_the_notice_for_all_projections() {
        let root = Path::new("/tmp/iss1358-root");
        let withheld = Projection::Withheld;
        assert_eq!(text_for(&withheld, "secret", root), WITHHELD_TEXT);
        assert_eq!(
            redact_document_for(&withheld, "body", root).unwrap(),
            WITHHELD_TEXT
        );
        assert_eq!(
            redact_document_lenient_for(&withheld, "body", root),
            WITHHELD_TEXT
        );
        assert_eq!(redact_display_for(&withheld, "body", root), WITHHELD_TEXT);
    }

    #[cfg(unix)]
    fn loaded_store(rows: &[(String, String)]) -> (tempfile::TempDir, StoreState) {
        use std::io::Write as _;
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

        let dir = tempfile::tempdir().unwrap();
        let store_dir = dir.path().join("home/.commandagent");
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&store_dir)
            .unwrap();
        let contents = rows
            .iter()
            .map(|(key, value)| format!("{key}={value}\n"))
            .collect::<String>();
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true).mode(0o600);
        let mut file = options.open(store_dir.join("credentials.env")).unwrap();
        file.write_all(contents.as_bytes()).unwrap();
        let state = credentials_store::load_from_home(&dir.path().join("home"));
        (dir, state)
    }

    #[cfg(unix)]
    #[test]
    fn loaded_store_is_scrubbed_and_withheld_returns_only_the_notice() {
        let root = tempfile::tempdir().unwrap();
        let secret = "iss1358-gui-store-secret-1234567890";
        let (_dir, state) = loaded_store(&[("CUSTOM_API_KEY".to_string(), secret.to_string())]);
        let process = vec![(
            "OPENAI_API_KEY".to_string(),
            "iss1358-openai-process-1234567890".to_string(),
        )];
        let Projection::Scrub(context) = projection_with(root.path(), &process, &state) else {
            panic!("a store within the cap must scrub");
        };
        assert!(context.contains(secret));
        assert!(context.contains("iss1358-openai-process-1234567890"));
        assert_eq!(
            text_for(&Projection::Withheld, secret, root.path()),
            WITHHELD_TEXT
        );
        assert!(
            !redact_document_for(&Projection::Withheld, secret, root.path())
                .unwrap()
                .contains(secret)
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_store_past_the_catalog_cap_withholds_and_one_fewer_fits() {
        let root = tempfile::tempdir().unwrap();
        let process = vec![
            (
                "OPENAI_API_KEY".to_string(),
                "iss1358-builtin-openai-known-0001".to_string(),
            ),
            (
                "GEMINI_API_KEY".to_string(),
                "iss1358-builtin-gemini-known-0002".to_string(),
            ),
            (
                "LM_STUDIO_API_TOKEN".to_string(),
                "iss1358-builtin-lmstudio-known-0003".to_string(),
            ),
        ];
        let rows = |count: usize| {
            (0..count)
                .map(|index| {
                    (
                        format!("CUSTOM_{index}_API_KEY"),
                        format!("iss1358-store-value-{index:05}-padded"),
                    )
                })
                .collect::<Vec<_>>()
        };
        let total = commandagent::sensitive_data::MAX_CATALOG_VALUES;

        let (_dir_over, over) = loaded_store(&rows(total - 2));
        assert!(matches!(
            projection_with(root.path(), &process, &over),
            Projection::Withheld
        ));

        let (_dir_fit, fits) = loaded_store(&rows(total - 3));
        let Projection::Scrub(context) = projection_with(root.path(), &process, &fits) else {
            panic!("a store within the cap must scrub");
        };
        assert!(context.contains("iss1358-store-value-00000-padded"));
    }

    #[test]
    fn configured_key_registration_failure_withholds_and_the_name_is_scrubbed() {
        let root = tempfile::tempdir().unwrap();
        let short_value = vec![("CUSTOM_KEY".to_string(), "short".to_string())];
        assert!(matches!(
            build_catalog_with_configured(
                root.path(),
                &short_value,
                &StoreState::Absent,
                Some("CUSTOM_KEY"),
            ),
            Err(Withheld)
        ));
        let built_in_short = vec![("OPENAI_API_KEY".to_string(), "short".to_string())];
        let catalog = match build_catalog_with_configured(
            root.path(),
            &built_in_short,
            &StoreState::Absent,
            None,
        ) {
            Ok(catalog) => catalog,
            Err(_) => panic!("an unregistrable built-in provider key must not withhold"),
        };
        assert!(!catalog.values().iter().any(|value| value == "short"));
        let short_name = vec![(
            "KEY".to_string(),
            "long-secret-value-1234567890".to_string(),
        )];
        assert!(matches!(
            build_catalog_with_configured(
                root.path(),
                &short_name,
                &StoreState::Absent,
                Some("KEY"),
            ),
            Err(Withheld)
        ));
        let valid = vec![(
            "CUSTOM_KEY".to_string(),
            "long-secret-value-1234567890".to_string(),
        )];
        let catalog = match build_catalog_with_configured(
            root.path(),
            &valid,
            &StoreState::Absent,
            Some("CUSTOM_KEY"),
        ) {
            Ok(catalog) => catalog,
            Err(_) => panic!("a registrable configured key must not withhold"),
        };
        let scrubbed = catalog.scrub("value long-secret-value-1234567890 name CUSTOM_KEY");
        assert!(
            !scrubbed.contains("long-secret-value-1234567890"),
            "{scrubbed}"
        );
        assert!(!scrubbed.contains("CUSTOM_KEY"), "{scrubbed}");
        assert!(scrubbed.contains("<redacted>"), "{scrubbed}");
        assert!(matches!(
            build_catalog_with_configured(
                root.path(),
                &valid,
                &StoreState::Absent,
                Some("OTHER_KEY"),
            ),
            Err(Withheld)
        ));
    }
}
